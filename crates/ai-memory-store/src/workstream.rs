//! Store operations for optional `ai-memory run` workstreams.

use std::collections::HashSet;
use std::str::FromStr as _;

use ai_memory_core::{
    AgentKind, ManagedNativeSessionReference, ManagedRunId, NativeSessionIdentity,
    NewWorkstreamEvent, ProjectId, Sanitizer, SessionId, WorkspaceId, WorkstreamEvent,
    WorkstreamEventKind, WorkstreamId, scrub_workstream_provenance,
};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use crate::session_transcript::EVENT_HAS_TEXT;
use crate::{StoreError, StoreResult};

const LEASE_MICROS: i64 = 90 * 1_000_000;
const ATTACH_LEASE_MIN_MICROS: i64 = 60_000_000;
const ATTACH_LEASE_MAX_MICROS: i64 = 86_400_000_000;
const MAX_WORKSTREAM_NAME_CHARS: usize = 128;
/// Store-boundary bound on a workstream event's free-text `content`
/// (16 KiB, matching the observation body). A backstop against unbounded
/// persistence, not a functional cap — the hook layer caps tighter.
const WORKSTREAM_CONTENT_MAX_BYTES: usize = 16 * 1024;

/// How a prepare request chooses the workstream for a repository/worktree.
#[derive(Debug, Clone)]
pub enum WorkstreamSelection {
    /// Continue the most recently selected workstream, creating `default` when
    /// the worktree has never used managed mode.
    Current,
    /// Select an existing named workstream.
    Named(String),
    /// Create and select a fresh named workstream.
    New(String),
}

impl WorkstreamSelection {
    /// Validate caller-controlled selection data before any scope mutation.
    pub fn validate(&self) -> StoreResult<()> {
        match self {
            Self::Current => Ok(()),
            Self::Named(name) | Self::New(name) => validate_workstream_name(name),
        }
    }
}

/// Authenticated authority for a managed-run mutation: finish (its preflight
/// and its import transaction), cancel, heartbeat, native-session link and
/// context acceptance.
///
/// Construct only from middleware extensions, never transcript metadata. Owner
/// filters are derived here so this boundary cannot request `OwnerFilter::Any`.
#[derive(Debug, Clone)]
pub struct ManagedRunAuthority {
    principal: crate::ProjectPrincipal,
    owner: ai_memory_core::OwnerFilter,
    distinguishes_operators: bool,
    project_policy: RunProjectPolicy,
}

#[derive(Debug, Clone, Copy)]
enum RunProjectPolicy {
    Grants,
    TrustedProxyLegacy,
}

impl ManagedRunAuthority {
    /// Reduce the actual HTTP auth extensions to one immutable finish authority.
    /// A DB user's attribution id remains authoritative without a viewer marker.
    #[must_use]
    pub fn from_auth(
        level: ai_memory_core::AuthLevel,
        viewer: Option<ai_memory_core::AuthorizedViewer>,
        user_id: Option<ai_memory_core::UserId>,
        actor: &ai_memory_core::ActorContext,
        trusted_proxy_identity: bool,
    ) -> Self {
        use ai_memory_core::AuthLevel;
        let user = viewer
            .map(ai_memory_core::AuthorizedViewer::user)
            .or(user_id);
        let principal = match level {
            AuthLevel::Root => crate::ProjectPrincipal::root(),
            AuthLevel::User => user.map_or_else(
                crate::ProjectPrincipal::anonymous,
                crate::ProjectPrincipal::user,
            ),
            AuthLevel::Anonymous => crate::ProjectPrincipal::anonymous(),
        };
        let owner = if level == AuthLevel::Anonymous {
            ai_memory_core::OwnerFilter::Unattributed
        } else {
            ai_memory_core::OwnerFilter::for_actor_context(actor)
        };
        // The real proxy middleware has an identity and User capability, but
        // no DB principal. Preserve its viewer-less project policy only when
        // this server actually enables trusted proxy authentication.
        let project_policy = match (level, user, actor.identity_key(), trusted_proxy_identity) {
            (AuthLevel::User, None, Some(_), true) => RunProjectPolicy::TrustedProxyLegacy,
            _ => RunProjectPolicy::Grants,
        };
        Self {
            principal,
            owner,
            distinguishes_operators: trusted_proxy_identity || level == AuthLevel::User,
            project_policy,
        }
    }
}

/// Resolve only the real run scope and owner, without creating a scope or
/// changing the active-project pointer. Both callers supply a SQL snapshot.
pub(crate) fn authorize_run_mutation(
    conn: &Connection,
    run_id: ManagedRunId,
    authority: &ManagedRunAuthority,
) -> StoreResult<()> {
    let (owner, workspace, project) = conn
        .query_row(
            "SELECT r.owner_user, w.workspace_id, w.project_id FROM managed_runs r \
             LEFT JOIN workstreams w ON w.id = r.workstream_id WHERE r.id = ?1",
            params![run_id.as_bytes()],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| StoreError::NotFound("managed run not found".into()))?;
    if !authority.owner.admits(owner.as_deref()) {
        return Err(StoreError::Forbidden(
            "managed run belongs to another operator",
        ));
    }
    let workspace = WorkspaceId::from_slice(&workspace)?;
    let project = ProjectId::from_slice(&project)?;
    let project_authz = crate::project_authz::resolve_project_authz_strict(
        conn,
        workspace,
        project,
        &authority.principal,
        authority.distinguishes_operators,
    )?;
    match authority.project_policy {
        RunProjectPolicy::TrustedProxyLegacy
            if !project_authz.reserved_global && !project_authz.private_profile =>
        {
            Ok(())
        }
        RunProjectPolicy::TrustedProxyLegacy | RunProjectPolicy::Grants => project_authz
            .authorize(crate::ProjectAccess::Write)
            .map_err(|failure| StoreError::Forbidden(failure.message())),
    }
}

/// Legacy remote-seeded checkout fingerprints to migrate onto canonical
/// fingerprints before selecting, listing, or renaming workstreams (#2423).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyWorkstreamFingerprints {
    /// Legacy repository fingerprint (`git-remotes\n{origin}`).
    pub repo_fingerprint: String,
    /// Legacy worktree fingerprint derived from `repo_fingerprint`.
    pub worktree_fingerprint: String,
}

/// Store-level input for opening a managed run.
#[derive(Debug, Clone)]
pub struct PrepareWorkstreamRun {
    /// Resolved workspace.
    pub workspace_id: WorkspaceId,
    /// Resolved project.
    pub project_id: ProjectId,
    /// Pin managed hook routing after an explicit, authorized ID selection.
    pub scope_by_id: bool,
    /// Repository identity hash.
    pub repo_fingerprint: String,
    /// Worktree identity hash.
    pub worktree_fingerprint: String,
    /// Host working directory.
    pub cwd: String,
    /// Harness being launched.
    pub agent: AgentKind,
    /// Prefer the newest linked harness that is also available locally.
    pub automatic_harness: bool,
    /// Harnesses with checkout-local resumable sessions.
    pub available_agents: Vec<AgentKind>,
    /// Workstream selection behavior.
    pub selection: WorkstreamSelection,
    /// Diagnostic lease owner.
    pub lease_owner: String,
}

/// Store-level result for a prepared managed run.
#[derive(Debug, Clone)]
pub struct PreparedWorkstreamRun {
    /// Selected workstream.
    pub workstream_id: WorkstreamId,
    /// Selected name.
    pub workstream_name: String,
    /// New invocation/lease id.
    pub run_id: ManagedRunId,
    /// Harness selected for this invocation.
    pub agent: AgentKind,
    /// Current native session for the requested harness.
    pub native_session_id: Option<String>,
    /// Last adapter cursor for that native session.
    pub source_cursor: Option<String>,
    /// Newest current session when this launch switches away from another
    /// harness.
    pub previous_native_session: Option<ManagedNativeSessionReference>,
    /// Last sequence already delivered to that native session.
    pub sync_after: i64,
    /// Workstream high-water mark assigned to the launch.
    pub sync_through: i64,
    /// Whether no harness has established this workstream yet, allowing the
    /// launcher to offer checkout-local native session adoption.
    pub may_adopt_existing_session: bool,
}

/// Result of binding a SessionStart to an exact or recovered managed run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedRunSessionLink {
    /// The supplied run was active and accepted the native session.
    Exact(ManagedRunId),
    /// A stale supplied id was replaced by the sole safe current candidate.
    Adopted(ManagedRunId),
    /// No live run matched the current repository and operator.
    NoMatch,
    /// More than one run matched, so choosing one would be unsafe.
    Ambiguous,
    /// The supplied active run disagreed with the request boundary.
    Refused,
}

/// Exact boundary used to link or recover one managed SessionStart.
#[derive(Debug, Clone)]
pub struct LinkOrAdoptManagedRunSession {
    /// Run id supplied by the child hook; it may be terminal for Codex.
    pub supplied_run_id: ManagedRunId,
    /// Already-resolved workspace receiving the SessionStart.
    pub workspace_id: WorkspaceId,
    /// Already-resolved project receiving the SessionStart.
    pub project_id: ProjectId,
    /// Checkout cwd the hook reported.
    pub cwd: String,
    /// Symlink-free spelling of `cwd`, when the client sent one.
    pub resolved_cwd: Option<String>,
    /// Harness reporting the native session.
    pub agent: AgentKind,
    /// Harness-native session id to bind exactly once.
    pub native_session_id: String,
    /// Topology-aware qualified operator identity, or shared `None`.
    pub owner_user: Option<String>,
}

/// Scope a later hook event of a managed run resolved to.
///
/// The SessionStart binding goes through [`LinkOrAdoptManagedRunSession`];
/// every later event carrying the run id goes through this, and both enforce
/// the same run boundary.
#[derive(Debug, Clone)]
pub struct LinkManagedRunSessionInScope {
    /// Run id the hook event carried.
    pub run_id: ManagedRunId,
    /// Workspace the event was admitted to.
    pub workspace_id: WorkspaceId,
    /// Project the event was admitted to.
    pub project_id: ProjectId,
    /// Harness reporting the native session.
    pub agent: AgentKind,
    /// Harness-native session id to bind.
    pub native_session_id: String,
    /// Topology-aware qualified operator identity, or shared `None`.
    pub owner_user: Option<String>,
}

/// Native hook identity checked before an ID-selected run may supply scope.
pub struct ManagedRunHookIdentity {
    /// Invocation named by the hook.
    pub run_id: ManagedRunId,
    /// Harness sending the hook.
    pub agent: AgentKind,
    /// Client checkout; required for startup and the first session binding.
    pub cwd: Option<String>,
    /// Symlink-free spelling of `cwd`, when the client sent one.
    pub resolved_cwd: Option<String>,
    /// Original, privacy-validated native session identifier.
    pub native_session_id: String,
    /// Operator derived from authenticated middleware.
    pub owner_user: Option<String>,
    /// Startup always checks the checkout, even for an already linked session.
    pub session_start: bool,
    /// The SessionStart boundary this hook reports (Claude Code, Codex or Antigravity).
    pub session_boundary: ManagedSessionBoundary,
}

/// A SessionStart `source` that may repoint an ID-selected run already linked
/// to another native session. Claude Code documents `clear` and `resume`
/// separately from `startup` and `compact`
/// (<https://code.claude.com/docs/en/hooks#sessionstart-input>); Codex emits
/// `startup` / `clear` for a fresh thread and `resume` when switching to or
/// resuming an existing thread. Antigravity documents no source at all
/// (<https://antigravity.google/docs/hooks/>), so its native hook names the
/// conversation an in-app `/clear` closed, as `clear:<conversation id>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedSessionBoundary {
    /// Any other event or source: the linked session must match exactly.
    Other,
    /// Fresh conversation (`/clear`, or Codex `startup` / `clear`) with a
    /// never-seen native id.
    Clear,
    /// Resumed conversation (`/resume`, or Codex `resume`).
    Resume,
    /// Fresh Antigravity conversation that replaced this one. A nested
    /// `agy -p` inherits the run id and starts a fresh conversation too, so the
    /// run must still hold the replaced conversation.
    Replaces(SessionId),
}

impl ManagedSessionBoundary {
    /// The boundary a hook's agent, event and `source` describe.
    #[must_use]
    pub fn from_session_start(agent: AgentKind, session_start: bool, source: Option<&str>) -> Self {
        if !session_start {
            return Self::Other;
        }
        match (agent, source) {
            (AgentKind::ClaudeCode, Some("clear")) => Self::Clear,
            (AgentKind::ClaudeCode, Some("resume")) => Self::Resume,
            (AgentKind::Codex, Some("clear" | "startup")) => Self::Clear,
            (AgentKind::Codex, Some("resume")) => Self::Resume,
            (AgentKind::AntigravityCli, Some(source)) => source
                .strip_prefix("clear:")
                .filter(|replaced| !replaced.is_empty())
                .map_or(Self::Other, |replaced| {
                    Self::Replaces(SessionId::from_native(replaced))
                }),
            _ => Self::Other,
        }
    }

    /// Whether `agent` may move a run on this boundary at all.
    fn relinks(self, agent: AgentKind) -> bool {
        match self {
            Self::Other => false,
            Self::Clear | Self::Resume => {
                matches!(agent, AgentKind::ClaudeCode | AgentKind::Codex)
            }
            Self::Replaces(_) => agent == AgentKind::AntigravityCli,
        }
    }

    /// Whether a run linked to `linked` is the one this boundary moves.
    fn leaves(self, linked: Option<&str>) -> bool {
        match self {
            Self::Replaces(replaced) => {
                linked.is_some_and(|linked| SessionId::from_native(linked) == replaced)
            }
            Self::Other | Self::Clear | Self::Resume => true,
        }
    }
}

fn kiro_v3_migrated_v2_uuid(id: &str) -> Option<uuid::Uuid> {
    let rest = id.strip_prefix("cli_")?;
    let (uuid, suffix) = rest.split_once('_')?;
    if !(1..=16).contains(&suffix.len()) || !suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return None;
    }
    uuid::Uuid::parse_str(uuid).ok()
}

/// Whether `reported` is a Kiro CLI v3 `cli_<uuid>_<suffix>` migrated copy of
/// the `linked` Kiro v2 `<uuid>` (or older `cli_<uuid>_<prior_suffix>`) of the
/// exact same UUID.
fn is_kiro_v3_migration_of(linked: &str, reported: &str) -> bool {
    if linked == reported {
        return false;
    }
    let Some(reported_uuid) = kiro_v3_migrated_v2_uuid(reported) else {
        return false;
    };
    uuid::Uuid::parse_str(linked).ok() == Some(reported_uuid)
        || kiro_v3_migrated_v2_uuid(linked) == Some(reported_uuid)
}

/// Read the opt-in scope without turning an arbitrary run ID into authority.
/// The caller must still authorize this scope and atomically link the native
/// session before using it; that link closes races between initial hooks.
pub(crate) fn pinned_hook_scope(
    conn: &Connection,
    input: &ManagedRunHookIdentity,
) -> StoreResult<Option<(WorkspaceId, ProjectId)>> {
    let tx = conn.unchecked_transaction()?;
    let pin: Option<(bool, bool, bool, i64)> = tx.query_row(
        "SELECT scope_by_id, native_session_linked_at IS NOT NULL, context_delivered, lease_expires_at \
         FROM managed_runs WHERE id = ?1",
        params![input.run_id.as_bytes()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).optional()?;
    let Some((true, linked, delivered, expires)) = pin else {
        return Ok(None);
    };
    let refused = || StoreError::ManagedRunBoundaryRefused;
    let run = ManagedRunBoundaryRow::read(&tx, input.run_id)?.ok_or_else(refused)?;
    let native = NativeSessionIdentity::parse(&input.native_session_id, &Sanitizer::builtin())
        .map_err(|_| refused())?;
    if run.state != "active" {
        // A shared Codex daemon can carry a terminal run id into the next
        // managed launch. Let Codex SessionStart fall through to
        // `link_or_adopt_native_session`, which enforces exact scope, cwd,
        // owner, agent, live lease, undelivered, never-linked, and
        // single-candidate uniqueness; keep non-Codex and non-SessionStart
        // terminal pins refused.
        if input.agent == AgentKind::Codex
            && input.session_start
            && run.agent == AgentKind::Codex.as_str()
        {
            return Ok(None);
        }
        return Err(refused());
    }
    let kiro_v3_migration = input.agent == AgentKind::KiroCli
        && run
            .native_session
            .as_deref()
            .is_some_and(|linked| is_kiro_v3_migration_of(linked, native.as_str()));
    if run.agent != input.agent.as_str()
        || run.owner_user != input.owner_user
        || ((linked || delivered)
            && run.native_session.as_deref() != Some(native.as_str())
            && !kiro_v3_migration
            && !(input.session_start
                && input.session_boundary.relinks(input.agent)
                && input.session_boundary.leaves(run.native_session.as_deref())))
        || ((input.session_start || !linked)
            && !run.is_checkout(input.cwd.as_deref(), input.resolved_cwd.as_deref()))
    {
        return Err(refused());
    }
    if expires <= Timestamp::now().as_microsecond() {
        return Err(StoreError::ManagedRunLeaseLapsed);
    }
    Ok(Some((
        WorkspaceId::from_slice(&run.workspace)?,
        ProjectId::from_slice(&run.project)?,
    )))
}

/// The project an `ai-memory run` launch resolved, found from the native
/// session it is running (#2620).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedLaunchScope {
    /// Workspace of the run's workstream.
    pub workspace_id: WorkspaceId,
    /// Project of the run's workstream.
    pub project_id: ProjectId,
    /// Current name of that workspace.
    pub workspace: String,
    /// Current name of that project.
    pub project: String,
    /// Directory the run was launched in.
    pub cwd: String,
}

impl ManagedLaunchScope {
    /// Whether `cwd` is the launch directory or inside it.
    #[must_use]
    pub fn covers(&self, cwd: &str) -> bool {
        crate::reader::cwd_within(&self.cwd, cwd)
    }
}

/// Resolve [`ManagedLaunchScope`] for one operator's native session.
///
/// Only a live lease with a linked session counts: a finished, expired or
/// lapsed run stops binding, and so does another operator's. A session the
/// hooks attached themselves (`hook-attach:`) is a direct launch, which keeps
/// following its hooks. A run opened with a `--project` name can differ from
/// the project capture records the session in; such a run is skipped, so
/// recall never splits from capture. A run selected by id pins capture too and
/// needs no such check. Two live runs of different projects claiming one
/// session answer `None` rather than a guess.
pub(crate) fn managed_launch_scope(
    conn: &Connection,
    native_session_id: &str,
    owner_user: Option<&str>,
) -> StoreResult<Option<ManagedLaunchScope>> {
    let mut stmt = conn.prepare_cached(
        "SELECT w.workspace_id, w.project_id, ws.name, p.name, w.cwd \
         FROM managed_runs r \
         JOIN workstreams w ON w.id = r.workstream_id \
         JOIN workspaces ws ON ws.id = w.workspace_id \
         JOIN projects p ON p.id = w.project_id \
         WHERE r.state = 'active' AND r.lease_expires_at > ?1 \
           AND r.native_session_id = ?2 AND r.native_session_linked_at IS NOT NULL \
           AND r.owner_user IS ?3 AND r.lease_owner NOT LIKE 'hook-attach:%' \
           AND (r.scope_by_id = 1 OR NOT EXISTS ( \
                SELECT 1 FROM sessions s WHERE s.id = ?4 \
                  AND (s.workspace_id <> w.workspace_id OR s.project_id <> w.project_id)))",
    )?;
    let rows = stmt.query_map(
        params![
            Timestamp::now().as_microsecond(),
            native_session_id,
            owner_user,
            ai_memory_core::SessionId::from_native(native_session_id).as_bytes(),
        ],
        |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let mut found: Option<ManagedLaunchScope> = None;
    for row in rows {
        let (workspace_id, project_id, workspace, project, cwd) = row?;
        let scope = ManagedLaunchScope {
            workspace_id: WorkspaceId::from_slice(&workspace_id)?,
            project_id: ProjectId::from_slice(&project_id)?,
            workspace,
            project,
            cwd,
        };
        match &found {
            Some(first)
                if (first.workspace_id, first.project_id)
                    != (scope.workspace_id, scope.project_id) =>
            {
                return Ok(None);
            }
            Some(_) => {}
            None => found = Some(scope),
        }
    }
    Ok(found)
}

/// Store-level finish input after the raw segment has been made durable.
#[derive(Debug, Clone)]
pub struct FinishWorkstreamRun {
    /// Configured, reusable privacy strip for the provenance storage boundary.
    pub sanitizer: Sanitizer,
    /// Managed invocation.
    pub run_id: ManagedRunId,
    /// Actual native session, when observed.
    pub native_session_id: Option<String>,
    /// Adapter cursor after export.
    pub source_cursor: Option<String>,
    /// Sanitized normalized events.
    pub events: Vec<NewWorkstreamEvent>,
    /// Close the run and advance its source cursor after this batch.
    pub complete: bool,
    /// Relative immutable raw-segment path.
    pub segment_path: Option<String>,
    /// Child exit code when available.
    pub exit_code: Option<i32>,
}

/// Result of an idempotent finish operation.
#[derive(Debug, Clone, Copy)]
pub struct FinishedWorkstreamRun {
    /// Number of newly indexed events.
    pub imported_events: usize,
    /// Current workstream high-water mark.
    pub latest_sequence: i64,
    /// Whether events were left out because their session was purged. The
    /// caller must not keep a raw copy of them either.
    pub session_purged: bool,
}

/// State needed to render the SessionStart synchronization packet.
#[derive(Debug, Clone)]
pub struct ManagedRunContext {
    /// Invocation id.
    pub run_id: ManagedRunId,
    /// Workstream id.
    pub workstream_id: WorkstreamId,
    /// Human-readable workstream name.
    pub workstream_name: String,
    /// Harness being launched.
    pub agent: AgentKind,
    /// Linked native session when SessionStart has already reported it.
    pub native_session_id: Option<String>,
    /// Newest current session from another harness when this run represents a
    /// harness switch.
    pub previous_native_session: Option<ManagedNativeSessionReference>,
    /// Lower delivery cursor.
    pub sync_after: i64,
    /// Assigned high-water mark.
    pub sync_through: i64,
    /// Whether context has already been returned for this invocation.
    pub context_delivered: bool,
    /// Repository checkpoint recorded by the latest event, if any.
    pub events: Vec<WorkstreamEvent>,
}

/// Lightweight status used by the host wrapper after the child exits.
#[derive(Debug, Clone)]
pub struct StoredManagedRunStatus {
    /// Invocation id.
    pub run_id: ManagedRunId,
    /// Workstream id.
    pub workstream_id: WorkstreamId,
    /// Harness.
    pub agent: AgentKind,
    /// Native session observed by hooks.
    pub native_session_id: Option<String>,
    /// Whether a session was linked during this run, rather than carried
    /// over from the workstream when the run was prepared.
    pub native_session_linked: bool,
    /// SessionStart delivery acknowledgement.
    pub context_delivered: bool,
    /// State string.
    pub state: String,
}

/// The project that already holds the native session a managed run asked to
/// link, when it is not the run's own project (#1993).
///
/// Only reported for a session with the run's harness and owner: the caller
/// owns that session, so naming its project discloses nothing new.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSessionHolder {
    /// Workspace holding the session.
    pub workspace: String,
    /// Project holding the session.
    pub project: String,
    /// That project's id.
    pub project_id: ProjectId,
    /// Project the managed run was prepared in.
    pub run_project: String,
    /// The run project's id.
    pub run_project_id: ProjectId,
    /// Workspace of the run project.
    pub run_workspace: String,
    /// The run project's legacy folder-name key, if it has one.
    pub run_legacy_name: Option<String>,
    /// Sessions already recorded in the run project.
    pub run_sessions: u64,
    /// Pages (every version) already written in the run project.
    pub run_pages: u64,
}

/// Checkout-local workstream metadata used by read-only discovery surfaces.
#[derive(Debug, Clone)]
pub struct StoredWorkstreamSummary {
    /// Stable workstream identifier.
    pub workstream_id: WorkstreamId,
    /// Human-readable workstream name.
    pub name: String,
    /// Creation timestamp in microseconds since the Unix epoch.
    pub created_at: i64,
    /// Most recent selection or import timestamp in microseconds.
    pub last_active_at: i64,
    /// Whether this is the checkout's most recently selected workstream.
    pub current: bool,
    /// Harnesses with a current native session, newest link first.
    pub linked_harnesses: Vec<AgentKind>,
}

/// Trusted lifecycle state shown by the operator workstream overview.
///
/// This deliberately does not infer intent from transcript text. In
/// particular, "waiting for input" cannot be distinguished reliably from an
/// assistant narrating a future step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkstreamOperationalStatus {
    /// The newest managed run holds an unexpired lease.
    Active,
    /// The newest run expired, exited unsuccessfully, or ended by signal.
    Interrupted,
    /// The newest run completed successfully and portable evidence exists.
    Completed,
    /// No portable evidence has been imported yet.
    Empty,
}

impl WorkstreamOperationalStatus {
    /// Stable display/filter name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Interrupted => "interrupted",
            Self::Completed => "completed",
            Self::Empty => "empty",
        }
    }
}

/// One bounded row in the root/operator managed-workstream overview.
///
/// Native session ids, checkout paths, repository fingerprints and lease
/// owner strings are intentionally absent: operators need lifecycle state,
/// not host-local or harness-local identifiers.
#[derive(Debug, Clone)]
pub struct OperationalWorkstreamSummary {
    /// Stable workstream identifier.
    pub workstream_id: WorkstreamId,
    /// Workspace display name.
    pub workspace_name: String,
    /// Project display name.
    pub project_name: String,
    /// Human-readable workstream name.
    pub name: String,
    /// Derived only from trusted run columns and event count.
    pub status: WorkstreamOperationalStatus,
    /// Newest run identifier, when the workstream has been launched.
    pub latest_run_id: Option<ManagedRunId>,
    /// Harness used by the newest run.
    pub latest_agent: Option<AgentKind>,
    /// Portable events imported across every run.
    pub event_count: u64,
    /// Harnesses with a current native-session link, newest first.
    pub linked_harnesses: Vec<AgentKind>,
    /// Last selection or import timestamp in microseconds.
    pub last_active_at: i64,
    /// Newest run start timestamp in microseconds.
    pub latest_started_at: Option<i64>,
    /// Newest run end timestamp in microseconds.
    pub latest_ended_at: Option<i64>,
}

fn operational_status(
    run_state: Option<&str>,
    lease_expires_at: Option<i64>,
    exit_code: Option<i32>,
    event_count: u64,
    now_us: i64,
) -> WorkstreamOperationalStatus {
    if run_state == Some("active") && lease_expires_at.is_some_and(|lease| lease > now_us) {
        return WorkstreamOperationalStatus::Active;
    }
    if run_state == Some("expired")
        || (run_state == Some("active") && lease_expires_at.is_none_or(|lease| lease <= now_us))
        || (run_state == Some("finished") && exit_code != Some(0))
    {
        return WorkstreamOperationalStatus::Interrupted;
    }
    if event_count == 0 {
        WorkstreamOperationalStatus::Empty
    } else {
        WorkstreamOperationalStatus::Completed
    }
}

/// How a rename addresses the workstream it retitles.
///
/// Both forms stay inside the caller's resolved scope: an id that belongs to
/// another workspace, project, or worktree is treated as absent rather than
/// renamed, so a guessed identifier cannot reach across the scope boundary
/// that `workstreams` is keyed on.
#[derive(Debug, Clone)]
pub enum WorkstreamSelector {
    /// Address by current name, unique within one checkout.
    Name(String),
    /// Address by stable id, as printed by the discovery listing.
    Id(WorkstreamId),
}

/// Store-level input for retitling one managed workstream.
#[derive(Debug, Clone)]
pub struct RenameWorkstream {
    /// Workspace holding the workstream.
    pub workspace_id: WorkspaceId,
    /// Project holding the workstream.
    pub project_id: ProjectId,
    /// Stable repository identity hash.
    pub repo_fingerprint: String,
    /// Stable worktree identity hash.
    pub worktree_fingerprint: String,
    /// Which workstream to retitle.
    pub selector: WorkstreamSelector,
    /// Replacement name, validated exactly like a `--new` name.
    pub new_name: String,
}

/// Outcome of a successful rename.
#[derive(Debug, Clone)]
pub struct RenamedWorkstream {
    /// The workstream that was retitled.
    pub workstream_id: WorkstreamId,
    /// Name before the rename.
    pub from: String,
    /// Name after the rename.
    pub to: String,
}

struct FinishRunRow {
    workstream: Vec<u8>,
    agent_wire: String,
    linked_session: Option<String>,
    state: String,
    sync_after: i64,
    sync_through: i64,
    context_delivered: bool,
    exit_code: Option<i32>,
}

struct LinkRunRow {
    workstream: Vec<u8>,
    agent: String,
    native_session: Option<String>,
    native_session_linked: bool,
    sync_through: i64,
    context_delivered: bool,
    scope_by_id: bool,
}

struct ManagedRunBoundaryRow {
    state: String,
    workspace: Vec<u8>,
    project: Vec<u8>,
    cwd: String,
    agent: String,
    owner_user: Option<String>,
    native_session: Option<String>,
}

impl ManagedRunBoundaryRow {
    const SELECT: &str = "SELECT mr.state, w.workspace_id, w.project_id, w.cwd, mr.agent_kind, \
                mr.owner_user, mr.native_session_id \
         FROM managed_runs mr JOIN workstreams w ON w.id = mr.workstream_id \
         WHERE mr.id = ?1";

    fn read(tx: &Transaction<'_>, run_id: ManagedRunId) -> StoreResult<Option<Self>> {
        Ok(tx
            .query_row(Self::SELECT, params![run_id.as_bytes()], |row| {
                Ok(Self {
                    state: row.get(0)?,
                    workspace: row.get(1)?,
                    project: row.get(2)?,
                    cwd: row.get(3)?,
                    agent: row.get(4)?,
                    owner_user: row.get(5)?,
                    native_session: row.get(6)?,
                })
            })
            .optional()?)
    }

    /// The scope and operator a native session may join this run from: the
    /// run's own project and its launching operator (a shared run admits only
    /// shared callers). SessionStart also pins the checkout through
    /// [`Self::is_checkout`]; a later event's `cwd` follows the agent around
    /// the checkout, so it is not compared there.
    fn admits(
        &self,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
        owner_user: Option<&str>,
    ) -> bool {
        self.workspace.as_slice() == workspace_id.as_bytes()
            && self.project.as_slice() == project_id.as_bytes()
            && self.owner_user.as_deref() == owner_user
    }

    /// Whether a hook event names this run's checkout, under either spelling.
    ///
    /// `ai-memory run` records the kernel's symlink-free working directory,
    /// while a harness that trusts `$PWD` (Antigravity does) reports the
    /// shell's logical path. Only the client can resolve its own filesystem,
    /// so it also sends the symlink-free spelling. Both come from the same
    /// caller, so accepting either admits nothing one alone could not claim. A
    /// resolved spelling never stands in for a missing `cwd`.
    fn is_checkout(&self, cwd: Option<&str>, resolved: Option<&str>) -> bool {
        cwd.is_some_and(|cwd| self.cwd == cwd || resolved == Some(self.cwd.as_str()))
    }
}

/// Atomically select a workstream, expire stale leases, and open one run.
#[cfg(test)]
pub(crate) fn prepare_run(
    conn: &mut Connection,
    input: &PrepareWorkstreamRun,
    owner_user: Option<&str>,
    force_unlock: bool,
    fresh: bool,
) -> StoreResult<PreparedWorkstreamRun> {
    prepare_run_with_legacy(conn, input, None, owner_user, force_unlock, fresh)
}

/// Atomically migrate any legacy remote-seeded workstreams, select a
/// workstream, expire stale leases, and open one run.
pub(crate) fn prepare_run_with_legacy(
    conn: &mut Connection,
    input: &PrepareWorkstreamRun,
    legacy: Option<&LegacyWorkstreamFingerprints>,
    owner_user: Option<&str>,
    force_unlock: bool,
    fresh: bool,
) -> StoreResult<PreparedWorkstreamRun> {
    if owner_user
        .is_some_and(|owner| ai_memory_core::IdentityKey::from_storage_key(owner).is_none())
    {
        return Err(StoreError::InvalidState(
            "invalid managed-run owner identity".into(),
        ));
    }
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE managed_runs SET state = 'expired', ended_at = ?1 \
         WHERE state = 'active' AND lease_expires_at <= ?1",
        params![now],
    )?;

    let (workstream_id, workstream_name) = select_workstream(&tx, input, legacy, now)?;
    let busy: Option<(Vec<u8>, String, i64, Option<String>)> = tx
        .query_row(
            "SELECT id, lease_owner, lease_expires_at, owner_user FROM managed_runs \
             WHERE workstream_id = ?1 AND state = 'active'",
            params![workstream_id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    if let Some((run_id, owner, expires, active_owner_user)) = busy {
        if force_unlock && active_owner_user.as_deref() == owner_user {
            tx.execute(
                "UPDATE managed_runs SET state = 'expired', ended_at = ?1, \
                 lease_expires_at = ?1 WHERE id = ?2 AND state = 'active'",
                params![now, run_id],
            )?;
        } else {
            return Err(StoreError::WorkstreamBusy(format!(
                "owned by {owner} until {}",
                Timestamp::from_microsecond(expires)
                    .map(|t| t.to_string())
                    .unwrap_or_else(|_| expires.to_string())
            )));
        }
    }

    let latest_sequence: i64 = tx.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM workstream_events WHERE workstream_id = ?1",
        params![workstream_id.as_bytes()],
        |row| row.get(0),
    )?;
    let agent = if input.automatic_harness {
        newest_available_agent(&tx, workstream_id, &input.available_agents)?.unwrap_or(input.agent)
    } else {
        input.agent
    };
    let native: Option<(String, Option<String>, i64)> = if fresh {
        None
    } else {
        tx.query_row(
            "SELECT native_session_id, source_cursor, delivery_cursor \
             FROM workstream_native_sessions \
             WHERE workstream_id = ?1 AND agent_kind = ?2 AND is_current = 1",
            params![workstream_id.as_bytes(), agent.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
    };
    let (native_session_id, source_cursor, sync_after) = native
        .map_or((None, None, 0), |(session, cursor, delivery)| {
            (Some(session), cursor, delivery)
        });
    let previous_native_session = tx
        .query_row(
            "SELECT agent_kind, native_session_id FROM workstream_native_sessions \
             WHERE workstream_id = ?1 AND is_current = 1 \
             ORDER BY updated_at DESC, agent_kind ASC LIMIT 1",
            params![workstream_id.as_bytes()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
        .and_then(|(previous_agent, previous_session)| {
            let previous_agent = AgentKind::from_wire(&previous_agent);
            (previous_agent != agent).then_some(ManagedNativeSessionReference {
                agent: previous_agent,
                native_session_id: previous_session,
            })
        });
    let established: i64 = tx.query_row(
        "SELECT CASE WHEN \
             EXISTS(SELECT 1 FROM workstream_native_sessions WHERE workstream_id = ?1) \
             OR EXISTS(SELECT 1 FROM workstream_events \
                       WHERE workstream_id = ?1 \
                         AND kind IN ('message', 'tool_call', 'tool_result', 'compaction')) \
             THEN 1 ELSE 0 END",
        params![workstream_id.as_bytes()],
        |row| row.get(0),
    )?;

    let run_id = ManagedRunId::new();
    tx.execute(
        "INSERT INTO managed_runs( \
             id, workstream_id, agent_kind, lease_owner, native_session_id, owner_user, state, \
             sync_after, sync_through, context_delivered, lease_expires_at, started_at, \
             previous_agent_kind, previous_native_session_id, scope_by_id \
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', ?7, ?8, 0, ?9, ?10, ?11, ?12, ?13)",
        params![
            run_id.as_bytes(),
            workstream_id.as_bytes(),
            agent.as_str(),
            input.lease_owner,
            native_session_id,
            owner_user,
            sync_after,
            latest_sequence,
            now + LEASE_MICROS,
            now,
            previous_native_session
                .as_ref()
                .map(|source| source.agent.as_str()),
            previous_native_session
                .as_ref()
                .map(|source| source.native_session_id.as_str()),
            input.scope_by_id,
        ],
    )?;
    tx.execute(
        "UPDATE workstreams SET selected_at = ?1, updated_at = ?1, cwd = ?2 WHERE id = ?3",
        params![now, input.cwd, workstream_id.as_bytes()],
    )?;
    tx.commit()?;

    Ok(PreparedWorkstreamRun {
        workstream_id,
        workstream_name,
        run_id,
        agent,
        native_session_id,
        source_cursor,
        previous_native_session,
        sync_after,
        sync_through: latest_sequence,
        may_adopt_existing_session: established == 0,
    })
}

fn newest_available_agent(
    tx: &Transaction<'_>,
    workstream_id: WorkstreamId,
    available: &[AgentKind],
) -> StoreResult<Option<AgentKind>> {
    let mut statement = tx.prepare(
        "SELECT agent_kind FROM workstream_native_sessions \
         WHERE workstream_id = ?1 AND is_current = 1 ORDER BY updated_at DESC",
    )?;
    let rows = statement.query_map(params![workstream_id.as_bytes()], |row| {
        row.get::<_, String>(0)
    })?;
    for row in rows {
        let agent = AgentKind::from_wire(&row?);
        if available.contains(&agent) {
            return Ok(Some(agent));
        }
    }
    Ok(None)
}

/// Re-key legacy remote-seeded workstreams in `(workspace_id, project_id)` to
/// canonical `(repo_fingerprint, worktree_fingerprint)` inside an active
/// transaction (#2423).
///
/// Any `UNIQUE(workspace_id, project_id, repo_fingerprint, worktree_fingerprint, name)`
/// collision with an already-canonical workstream is preserved by giving only
/// the legacy row a deterministic disambiguator before the coordinate update
/// (matching `merge_project`).
fn rekey_legacy_workstreams(
    tx: &Transaction<'_>,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    repo_fingerprint: &str,
    worktree_fingerprint: &str,
    legacy: Option<&LegacyWorkstreamFingerprints>,
) -> StoreResult<u64> {
    let Some(legacy) = legacy else {
        return Ok(0);
    };
    if legacy.repo_fingerprint.trim().is_empty()
        || legacy.worktree_fingerprint.trim().is_empty()
        || (legacy.repo_fingerprint == repo_fingerprint
            && legacy.worktree_fingerprint == worktree_fingerprint)
    {
        return Ok(0);
    }
    tx.execute(
        "UPDATE workstreams \
         SET name = name || '-legacy-' || lower(hex(id)) \
         WHERE workspace_id = ?1 AND project_id = ?2 \
           AND repo_fingerprint = ?3 AND worktree_fingerprint = ?4 \
           AND EXISTS ( \
               SELECT 1 FROM workstreams d \
               WHERE d.workspace_id = ?1 AND d.project_id = ?2 \
                 AND d.repo_fingerprint = ?5 AND d.worktree_fingerprint = ?6 \
                 AND d.name = workstreams.name \
           )",
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            legacy.repo_fingerprint,
            legacy.worktree_fingerprint,
            repo_fingerprint,
            worktree_fingerprint,
        ],
    )?;
    let moved = tx.execute(
        "UPDATE workstreams \
         SET repo_fingerprint = ?5, worktree_fingerprint = ?6 \
         WHERE workspace_id = ?1 AND project_id = ?2 \
           AND repo_fingerprint = ?3 AND worktree_fingerprint = ?4",
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            legacy.repo_fingerprint,
            legacy.worktree_fingerprint,
            repo_fingerprint,
            worktree_fingerprint,
        ],
    )?;
    Ok(moved as u64)
}

fn select_workstream(
    tx: &Transaction<'_>,
    input: &PrepareWorkstreamRun,
    legacy: Option<&LegacyWorkstreamFingerprints>,
    now: i64,
) -> StoreResult<(WorkstreamId, String)> {
    rekey_legacy_workstreams(
        tx,
        input.workspace_id,
        input.project_id,
        &input.repo_fingerprint,
        &input.worktree_fingerprint,
        legacy,
    )?;
    match &input.selection {
        WorkstreamSelection::New(name) => {
            validate_workstream_name(name)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM workstreams \
                 WHERE workspace_id = ?1 AND project_id = ?2 \
                   AND repo_fingerprint = ?3 AND worktree_fingerprint = ?4 AND name = ?5)",
                params![
                    input.workspace_id.as_bytes(),
                    input.project_id.as_bytes(),
                    input.repo_fingerprint,
                    input.worktree_fingerprint,
                    name,
                ],
                |row| row.get(0),
            )?;
            if exists {
                return Err(StoreError::Duplicate(format!(
                    "workstream '{name}' already exists; select it with --workstream"
                )));
            }
            insert_workstream(tx, input, name, now)
        }
        WorkstreamSelection::Named(name) => {
            validate_workstream_name(name)?;
            find_named_workstream(tx, input, name)?
                .ok_or_else(|| StoreError::NotFound(format!("managed workstream '{name}'")))
        }
        WorkstreamSelection::Current => {
            let current = tx
                .query_row(
                    "SELECT id, name FROM workstreams \
                     WHERE workspace_id = ?1 AND project_id = ?2 \
                       AND repo_fingerprint = ?3 AND worktree_fingerprint = ?4 \
                     ORDER BY selected_at DESC, id DESC LIMIT 1",
                    params![
                        input.workspace_id.as_bytes(),
                        input.project_id.as_bytes(),
                        input.repo_fingerprint,
                        input.worktree_fingerprint,
                    ],
                    |row| {
                        let id: Vec<u8> = row.get(0)?;
                        let name: String = row.get(1)?;
                        Ok((id, name))
                    },
                )
                .optional()?;
            match current {
                Some((id, name)) => Ok((WorkstreamId::from_slice(&id)?, name)),
                None => insert_workstream(tx, input, "default", now),
            }
        }
    }
}

fn find_named_workstream(
    tx: &Transaction<'_>,
    input: &PrepareWorkstreamRun,
    name: &str,
) -> StoreResult<Option<(WorkstreamId, String)>> {
    let row = tx
        .query_row(
            "SELECT id, name FROM workstreams \
             WHERE workspace_id = ?1 AND project_id = ?2 \
               AND repo_fingerprint = ?3 AND worktree_fingerprint = ?4 AND name = ?5",
            params![
                input.workspace_id.as_bytes(),
                input.project_id.as_bytes(),
                input.repo_fingerprint,
                input.worktree_fingerprint,
                name,
            ],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    row.map(|(id, name)| Ok((WorkstreamId::from_slice(&id)?, name)))
        .transpose()
}

fn insert_workstream(
    tx: &Transaction<'_>,
    input: &PrepareWorkstreamRun,
    name: &str,
    now: i64,
) -> StoreResult<(WorkstreamId, String)> {
    let id = WorkstreamId::new();
    tx.execute(
        "INSERT INTO workstreams( \
             id, workspace_id, project_id, repo_fingerprint, worktree_fingerprint, \
             name, cwd, created_at, selected_at, updated_at \
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?8)",
        params![
            id.as_bytes(),
            input.workspace_id.as_bytes(),
            input.project_id.as_bytes(),
            input.repo_fingerprint,
            input.worktree_fingerprint,
            name,
            input.cwd,
            now,
        ],
    )?;
    Ok((id, name.to_string()))
}

fn validate_workstream_name(name: &str) -> StoreResult<()> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_WORKSTREAM_NAME_CHARS
        || trimmed.chars().any(char::is_control)
        || trimmed.contains(['/', '\\'])
    {
        return Err(StoreError::InvalidState(format!(
            "invalid workstream name '{name}'"
        )));
    }
    Ok(())
}

/// Extend the lease for an active managed run.
///
/// The timestamp may have lapsed during a server outage. It remains renewable
/// until another prepare transaction atomically expires this row and grants a
/// replacement run. Finished, cancelled, and superseded runs stay terminal.
pub(crate) fn heartbeat(conn: &mut Connection, run_id: ManagedRunId) -> StoreResult<bool> {
    let now = Timestamp::now().as_microsecond();
    let changed = conn.execute(
        "UPDATE managed_runs SET lease_expires_at = ?1 \
         WHERE id = ?2 AND state = 'active'",
        params![now + LEASE_MICROS, run_id.as_bytes()],
    )?;
    Ok(changed > 0)
}

/// The active managed run a hook-attached session owns, after its lease was
/// extended.
#[derive(Debug, Clone)]
pub struct RenewedAttachLease {
    /// The attached run whose lease was extended.
    pub run_id: ManagedRunId,
    /// The workstream that run belongs to.
    pub workstream_id: WorkstreamId,
}

/// Renew the lease of the active managed run a directly-launched (hook-attached,
/// #2113) session owns, located by its native session id inside the caller's own
/// scope and operator. A directly-launched session has no wrapper heartbeat, so
/// every one of its hook events renews here instead, pushing the lease out by
/// `lease_micros` (the marker's `lease_idle_secs`) so the run lapses only after
/// that much idle time.
///
/// Returns `None` when no *still-live* active run exists for this exact
/// `(workspace, project, agent, native session, owner)`. This is the attach
/// isolation boundary: a foreign operator or a foreign `(workspace, project)`
/// can neither locate nor extend another session's attach lease, and a lease
/// that has already lapsed is not silently revived — the session must re-attach
/// so a workstream another session has since claimed is never stolen back.
pub(crate) fn renew_attached_lease(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    agent: AgentKind,
    native_session_id: &str,
    owner_user: Option<&str>,
    lease_micros: i64,
) -> StoreResult<Option<RenewedAttachLease>> {
    let native_identity =
        match NativeSessionIdentity::parse(native_session_id, &Sanitizer::builtin()) {
            Ok(id) => id,
            Err(_) => return Ok(None),
        };
    let now = Timestamp::now().as_microsecond();
    let lease_micros = lease_micros.clamp(ATTACH_LEASE_MIN_MICROS, ATTACH_LEASE_MAX_MICROS);
    let renewed_expiry = now.saturating_add(lease_micros);
    let tx = conn.transaction()?;
    // Scope + operator + still-live are all guards, not conveniences: dropping
    // the `owner_user` or workspace/project predicate would let any session renew
    // (and thereby hold) another operator's or project's workstream lease.
    let found: Option<(Vec<u8>, Vec<u8>)> = tx
        .query_row(
            "SELECT r.id, r.workstream_id FROM managed_runs r \
             JOIN workstream_native_sessions s \
               ON s.workstream_id = r.workstream_id AND s.agent_kind = r.agent_kind \
             JOIN workstreams w ON w.id = r.workstream_id \
             WHERE r.state = 'active' AND r.agent_kind = ?1 \
               AND s.native_session_id = ?2 AND s.is_current = 1 \
               AND w.workspace_id = ?3 AND w.project_id = ?4 \
               AND r.owner_user IS ?5 \
               AND r.lease_expires_at > ?6 \
             LIMIT 1",
            params![
                agent.as_str(),
                native_identity.as_str(),
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                owner_user,
                now,
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((run_id, workstream_id)) = found else {
        return Ok(None);
    };
    tx.execute(
        "UPDATE managed_runs SET lease_expires_at = ?1 WHERE id = ?2 AND state = 'active'",
        params![renewed_expiry, run_id],
    )?;
    tx.commit()?;
    Ok(Some(RenewedAttachLease {
        run_id: ManagedRunId::from_slice(&run_id)?,
        workstream_id: WorkstreamId::from_slice(&workstream_id)?,
    }))
}

/// Parameters for polling and renewing a hook-attached session's managed run (#2113).
#[derive(Debug, Clone)]
pub struct PollAttachedSession {
    /// Authorized workspace id.
    pub workspace_id: WorkspaceId,
    /// Authorized project id.
    pub project_id: ProjectId,
    /// Host-computed repository fingerprint (64 lowercase hex chars).
    pub repo_fingerprint: String,
    /// Host-computed worktree fingerprint (64 lowercase hex chars).
    pub worktree_fingerprint: String,
    /// Harness kind (`claude-code`).
    pub agent: AgentKind,
    /// Native session identifier reported by the hook.
    pub native_session_id: String,
    /// Authenticated operator key, when operators are distinguished.
    pub owner_user: Option<String>,
    /// Idle lease duration in microseconds (clamped to `60s..=86400s`).
    pub lease_micros: i64,
}

/// Inspect and renew a hook-attached session's managed run (#2113).
///
/// Enforces exact `(workspace_id, project_id, repo_fingerprint, worktree_fingerprint,
/// agent_kind, native_session_id, owner_user)` isolation and only considers runs
/// opened by hook attach (`lease_owner LIKE 'hook-attach:%'`).
///
/// - When the latest matching run is still live, extends its lease and returns
///   [`ai_memory_core::AttachedSessionState::Active`] with the persisted `source_cursor`.
/// - When its idle lease lapsed and a newer run opened on the same workstream,
///   returns [`ai_memory_core::AttachedSessionState::Superseded`] without touching
///   the newer run.
/// - When its idle lease lapsed and NO newer run claimed the workstream, opens a
///   fresh successor `hook-attach` run on that workstream so an idle session
///   resuming after a pause keeps contributing to its own unclaimed workstream.
pub(crate) fn poll_attached_session(
    conn: &mut Connection,
    input: &PollAttachedSession,
) -> StoreResult<ai_memory_core::PollAttachedSessionResponse> {
    let native_identity =
        match NativeSessionIdentity::parse(&input.native_session_id, &Sanitizer::builtin()) {
            Ok(id) => id,
            Err(_) => return Ok(ai_memory_core::PollAttachedSessionResponse::unattached()),
        };
    let now = Timestamp::now().as_microsecond();
    let lease_micros = input
        .lease_micros
        .clamp(ATTACH_LEASE_MIN_MICROS, ATTACH_LEASE_MAX_MICROS);
    let renewed_expiry = now.saturating_add(lease_micros);
    let tx = conn.transaction()?;

    type AttachedRow = (i64, Vec<u8>, Vec<u8>, String, String, i64, String);
    let row: Option<AttachedRow> = tx
        .query_row(
            "SELECT r.rowid, r.id, w.id, w.name, r.state, r.lease_expires_at, r.lease_owner \
             FROM managed_runs r \
             JOIN workstreams w ON w.id = r.workstream_id \
             WHERE w.workspace_id = ?1 AND w.project_id = ?2 \
               AND w.repo_fingerprint = ?3 AND w.worktree_fingerprint = ?4 \
               AND r.agent_kind = ?5 AND r.native_session_id = ?6 \
               AND r.owner_user IS ?7 AND r.lease_owner LIKE 'hook-attach:%' \
             ORDER BY r.rowid DESC LIMIT 1",
            params![
                input.workspace_id.as_bytes(),
                input.project_id.as_bytes(),
                input.repo_fingerprint,
                input.worktree_fingerprint,
                input.agent.as_str(),
                native_identity.as_str(),
                input.owner_user,
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((run_rowid, run_bytes, ws_bytes, ws_name, state, lease_expires_at, lease_owner)) = row
    else {
        return Ok(ai_memory_core::PollAttachedSessionResponse::unattached());
    };
    if state == "finished" {
        return Ok(ai_memory_core::PollAttachedSessionResponse::unattached());
    }
    let workstream_id = WorkstreamId::from_slice(&ws_bytes)?;
    let source_cursor: Option<String> = tx
        .query_row(
            "SELECT source_cursor FROM workstream_native_sessions \
             WHERE workstream_id = ?1 AND agent_kind = ?2 AND native_session_id = ?3",
            params![ws_bytes, input.agent.as_str(), native_identity.as_str()],
            |row| row.get(0),
        )
        .optional()?
        .flatten();

    if state == "active" && lease_expires_at > now {
        let new_expiry = lease_expires_at.max(renewed_expiry);
        tx.execute(
            "UPDATE managed_runs SET lease_expires_at = ?1 WHERE id = ?2 AND state = 'active'",
            params![new_expiry, run_bytes],
        )?;
        tx.commit()?;
        return Ok(ai_memory_core::PollAttachedSessionResponse {
            state: ai_memory_core::AttachedSessionState::Active,
            run_id: Some(ManagedRunId::from_slice(&run_bytes)?),
            workstream_id: Some(workstream_id),
            workstream_name: Some(ws_name),
            source_cursor,
        });
    }

    if state == "active" {
        tx.execute(
            "UPDATE managed_runs SET state = 'expired', ended_at = COALESCE(ended_at, ?1) \
             WHERE id = ?2 AND state = 'active'",
            params![now, run_bytes],
        )?;
    }

    let superseded: bool = tx.query_row(
        "SELECT EXISTS( \
             SELECT 1 FROM managed_runs r2 \
             WHERE r2.workstream_id = ?1 \
               AND (r2.rowid > ?2 OR (r2.state = 'active' AND r2.lease_expires_at > ?3)) \
         )",
        params![ws_bytes, run_rowid, now],
        |row| row.get(0),
    )?;
    if superseded {
        tx.commit()?;
        return Ok(ai_memory_core::PollAttachedSessionResponse {
            state: ai_memory_core::AttachedSessionState::Superseded,
            run_id: None,
            workstream_id: Some(workstream_id),
            workstream_name: Some(ws_name),
            source_cursor: None,
        });
    }

    // Idle lapse with no superseding claim: expire any stale active rows and
    // open a fresh successor run on the same workstream so this session keeps
    // contributing seamlessly without reviving a terminal run id.
    let latest_sequence: i64 = tx.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM workstream_events WHERE workstream_id = ?1",
        params![ws_bytes],
        |row| row.get(0),
    )?;
    let successor_id = ManagedRunId::new();
    tx.execute(
        "INSERT INTO managed_runs( \
             id, workstream_id, agent_kind, lease_owner, native_session_id, \
             native_session_linked_at, owner_user, state, sync_after, sync_through, \
             context_delivered, lease_expires_at, started_at, scope_by_id \
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8, ?8, 1, ?9, ?6, 0)",
        params![
            successor_id.as_bytes(),
            ws_bytes,
            input.agent.as_str(),
            lease_owner,
            native_identity.as_str(),
            now,
            input.owner_user,
            latest_sequence,
            renewed_expiry,
        ],
    )?;
    tx.execute(
        "UPDATE workstream_native_sessions SET is_current = 0, updated_at = ?1 \
         WHERE workstream_id = ?2 AND agent_kind = ?3 AND native_session_id <> ?4",
        params![
            now,
            ws_bytes,
            input.agent.as_str(),
            native_identity.as_str()
        ],
    )?;
    tx.execute(
        "INSERT INTO workstream_native_sessions( \
             workstream_id, agent_kind, native_session_id, is_current, source_cursor, \
             delivery_cursor, created_at, updated_at \
         ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?6) \
         ON CONFLICT(workstream_id, agent_kind, native_session_id) DO UPDATE SET \
             is_current = 1, \
             delivery_cursor = MAX(workstream_native_sessions.delivery_cursor, excluded.delivery_cursor), \
             updated_at = excluded.updated_at",
        params![
            ws_bytes,
            input.agent.as_str(),
            native_identity.as_str(),
            source_cursor,
            latest_sequence,
            now,
        ],
    )?;
    tx.execute(
        "UPDATE workstreams SET updated_at = ?1 WHERE id = ?2",
        params![now, ws_bytes],
    )?;
    tx.commit()?;
    Ok(ai_memory_core::PollAttachedSessionResponse {
        state: ai_memory_core::AttachedSessionState::Active,
        run_id: Some(successor_id),
        workstream_id: Some(workstream_id),
        workstream_name: Some(ws_name),
        source_cursor,
    })
}

/// Release any still-active hook-attached managed run for `(workspace, project,
/// agent, native_session_id, owner_user)` on `SessionEnd` (#2113).
///
/// Returns `true` when the session ended as a non-superseded hook-attached
/// session (either already `finished` by the host `SessionEnd` sync or released
/// here), signaling `/hook` not to emit a duplicate legacy handoff baton.
pub(crate) fn release_attached_lease(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    agent: AgentKind,
    native_session_id: &str,
    owner_user: Option<&str>,
) -> StoreResult<bool> {
    let native_identity =
        match NativeSessionIdentity::parse(native_session_id, &Sanitizer::builtin()) {
            Ok(id) => id,
            Err(_) => return Ok(false),
        };
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let row: Option<(i64, Vec<u8>, Vec<u8>, String)> = tx
        .query_row(
            "SELECT r.rowid, r.id, r.workstream_id, r.state \
             FROM managed_runs r \
             JOIN workstreams w ON w.id = r.workstream_id \
             WHERE w.workspace_id = ?1 AND w.project_id = ?2 \
               AND r.agent_kind = ?3 AND r.native_session_id = ?4 \
               AND r.owner_user IS ?5 AND r.lease_owner LIKE 'hook-attach:%' \
             ORDER BY r.rowid DESC LIMIT 1",
            params![
                workspace_id.as_bytes(),
                project_id.as_bytes(),
                agent.as_str(),
                native_identity.as_str(),
                owner_user,
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((run_rowid, run_bytes, ws_bytes, state)) = row else {
        return Ok(false);
    };
    let superseded: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM managed_runs r2 WHERE r2.workstream_id = ?1 AND r2.rowid > ?2)",
        params![ws_bytes, run_rowid],
        |row| row.get(0),
    )?;
    if superseded {
        return Ok(false);
    }
    match state.as_str() {
        "finished" => Ok(true),
        "active" => {
            tx.execute(
                "UPDATE managed_runs SET state = 'finished', ended_at = ?1, \
                     lease_expires_at = ?1, exit_code = COALESCE(exit_code, 0) \
                 WHERE id = ?2 AND state = 'active'",
                params![now, run_bytes],
            )?;
            tx.commit()?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Release an active managed-run lease without importing any events.
pub(crate) fn cancel_run(conn: &mut Connection, run_id: ManagedRunId) -> StoreResult<bool> {
    let now = Timestamp::now().as_microsecond();
    let changed = conn.execute(
        "UPDATE managed_runs SET state = 'expired', ended_at = ?1, lease_expires_at = ?1 \
         WHERE id = ?2 AND state = 'active'",
        params![now, run_id.as_bytes()],
    )?;
    Ok(changed > 0)
}

/// Expire active managed-run leases matching an exact non-attach `lease_owner`
/// within one scope and operator bucket (#2795).
pub(crate) fn cancel_runs_by_lease_owner(
    conn: &mut Connection,
    authority: Option<&ManagedRunAuthority>,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    owner_user: Option<&str>,
    lease_owner: &str,
) -> StoreResult<usize> {
    let trimmed = lease_owner.trim();
    if trimmed.is_empty()
        || lease_owner.len() > 256
        || lease_owner.chars().any(char::is_control)
        || trimmed.eq_ignore_ascii_case("hook-attach")
        || trimmed
            .get(..12)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("hook-attach:"))
    {
        return Err(StoreError::InvalidState(
            "invalid lease_owner for managed-run cancellation".into(),
        ));
    }
    if let Some(authority) = authority {
        let project_authz = crate::project_authz::resolve_project_authz_strict(
            conn,
            workspace_id,
            project_id,
            &authority.principal,
            authority.distinguishes_operators,
        )?;
        match authority.project_policy {
            RunProjectPolicy::TrustedProxyLegacy
                if !project_authz.reserved_global && !project_authz.private_profile => {}
            RunProjectPolicy::TrustedProxyLegacy | RunProjectPolicy::Grants => project_authz
                .authorize(crate::ProjectAccess::Write)
                .map_err(|failure| StoreError::Forbidden(failure.message()))?,
        }
    }
    let now = Timestamp::now().as_microsecond();
    let changed = conn.execute(
        "UPDATE managed_runs SET state = 'expired', ended_at = ?5, lease_expires_at = ?5 \
         WHERE state = 'active' \
           AND workstream_id IN ( \
               SELECT id FROM workstreams WHERE workspace_id = ?1 AND project_id = ?2 \
           ) \
           AND owner_user IS ?3 \
           AND lease_owner = ?4 \
           AND lease_owner NOT LIKE 'hook-attach:%'",
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            owner_user,
            lease_owner,
            now,
        ],
    )?;
    Ok(changed)
}

/// Link the native session reported by a managed child hook.
pub(crate) fn link_native_session(
    conn: &mut Connection,
    run_id: ManagedRunId,
    agent: AgentKind,
    native_session_id: &str,
) -> StoreResult<bool> {
    let native_identity =
        match NativeSessionIdentity::parse(native_session_id, &Sanitizer::builtin()) {
            Ok(id) => id,
            Err(_) => return Ok(false),
        };
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let linked = link_native_session_in_transaction(
        &tx,
        run_id,
        agent,
        &native_identity,
        now,
        ManagedSessionBoundary::Other,
    )?;
    tx.commit()?;
    Ok(linked)
}

fn link_native_session_in_transaction(
    tx: &Transaction<'_>,
    run_id: ManagedRunId,
    agent: AgentKind,
    native_session_id: &NativeSessionIdentity,
    now: i64,
    boundary: ManagedSessionBoundary,
) -> StoreResult<bool> {
    let native_session_id = native_session_id.as_str();
    let run: Option<LinkRunRow> = tx
        .query_row(
            "SELECT workstream_id, agent_kind, native_session_id, \
                    native_session_linked_at IS NOT NULL, sync_through, context_delivered, scope_by_id \
             FROM managed_runs WHERE id = ?1 AND state = 'active'",
            params![run_id.as_bytes()],
            |row| {
                Ok(LinkRunRow {
                    workstream: row.get(0)?,
                    agent: row.get(1)?,
                    native_session: row.get(2)?,
                    native_session_linked: row.get(3)?,
                    sync_through: row.get(4)?,
                    context_delivered: row.get(5)?,
                    scope_by_id: row.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(run) = run else {
        return Ok(false);
    };
    if run.agent != agent.as_str() {
        return Ok(false);
    }
    let kiro_v3_migration = agent == AgentKind::KiroCli
        && run
            .native_session
            .as_deref()
            .is_some_and(|linked| is_kiro_v3_migration_of(linked, native_session_id));
    if run.scope_by_id || kiro_v3_migration {
        // A native session already captured in another scope or by another
        // operator cannot be adopted just because it lives in the same cwd.
        let foreign: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s \
             JOIN managed_runs mr ON mr.id = ?1 JOIN workstreams w ON w.id = mr.workstream_id \
             WHERE s.id = ?2 AND (s.workspace_id <> w.workspace_id OR s.project_id <> w.project_id \
               OR s.agent_kind <> mr.agent_kind OR s.actor_user IS NOT mr.owner_user))",
            params![
                run_id.as_bytes(),
                ai_memory_core::SessionId::from_native(native_session_id).as_bytes()
            ],
            |row| row.get(0),
        )?;
        if foreign {
            return Ok(false);
        }
    }
    if kiro_v3_migration {
        let admitted: bool = tx.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM managed_runs \
                 WHERE id <> ?1 AND agent_kind = ?2 AND native_session_id = ?3 \
                   AND state = 'active') \
             AND NOT EXISTS(SELECT 1 FROM workstream_native_sessions wns \
                 JOIN workstreams w ON w.id = wns.workstream_id \
                 JOIN workstreams cur ON cur.id = ?4 \
                 WHERE wns.agent_kind = ?2 AND wns.native_session_id = ?3 \
                   AND (w.workspace_id <> cur.workspace_id OR w.project_id <> cur.project_id)) \
             AND NOT EXISTS(SELECT 1 FROM managed_runs mr \
                 JOIN managed_runs cur ON cur.id = ?1 \
                 WHERE mr.id <> cur.id AND mr.agent_kind = ?2 AND mr.native_session_id = ?3 \
                   AND mr.owner_user IS NOT cur.owner_user)",
            params![
                run_id.as_bytes(),
                agent.as_str(),
                native_session_id,
                run.workstream,
            ],
            |row| row.get(0),
        )?;
        if !admitted {
            return Ok(false);
        }
    } else if (run.context_delivered || run.native_session_linked)
        && run
            .native_session
            .as_deref()
            .is_some_and(|linked| linked != native_session_id)
    {
        if !run.scope_by_id
            || !boundary.relinks(agent)
            || !boundary.leaves(run.native_session.as_deref())
        {
            return Ok(false);
        }
        let admitted = if boundary != ManagedSessionBoundary::Resume {
            // A clear/startup starts a fresh conversation. Refuse an old binding
            // (including another workstream's) so a delayed spool replay of a
            // clear cannot rewind the run.
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM workstream_native_sessions \
                 WHERE agent_kind = ?1 AND native_session_id = ?2)",
                params![agent.as_str(), native_session_id],
                |row| row.get::<_, bool>(0),
            )?
        } else if agent == AgentKind::ClaudeCode {
            // A Claude resume returns to an earlier conversation, so only one this
            // workstream already held qualifies, and never one another live
            // run currently holds: a parallel harness keeps its own session.
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM workstream_native_sessions \
                     WHERE workstream_id = ?1 AND agent_kind = ?2 AND native_session_id = ?3) \
                 AND NOT EXISTS(SELECT 1 FROM managed_runs \
                     WHERE id <> ?4 AND agent_kind = ?2 AND native_session_id = ?3 \
                       AND state = 'active')",
                params![
                    run.workstream,
                    agent.as_str(),
                    native_session_id,
                    run_id.as_bytes()
                ],
                |row| row.get::<_, bool>(0),
            )?
        } else {
            // A Codex resume may switch to any thread in the same scope and
            // operator bucket that is not currently held by another active run,
            // not bound to a foreign workstream scope, and not previously held
            // by another operator's managed run. (The `sessions` table foreign
            // check already ran above for `run.scope_by_id`.)
            tx.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM managed_runs \
                     WHERE id <> ?1 AND agent_kind = ?2 AND native_session_id = ?3 \
                       AND state = 'active') \
                 AND NOT EXISTS(SELECT 1 FROM workstream_native_sessions wns \
                     JOIN workstreams w ON w.id = wns.workstream_id \
                     JOIN workstreams cur ON cur.id = ?4 \
                     WHERE wns.agent_kind = ?2 AND wns.native_session_id = ?3 \
                       AND (w.workspace_id <> cur.workspace_id OR w.project_id <> cur.project_id)) \
                 AND NOT EXISTS(SELECT 1 FROM managed_runs mr \
                     JOIN managed_runs cur ON cur.id = ?1 \
                     WHERE mr.id <> cur.id AND mr.agent_kind = ?2 AND mr.native_session_id = ?3 \
                       AND mr.owner_user IS NOT cur.owner_user)",
                params![
                    run_id.as_bytes(),
                    agent.as_str(),
                    native_session_id,
                    run.workstream,
                ],
                |row| row.get::<_, bool>(0),
            )?
        };
        if !admitted {
            return Ok(false);
        }
    }
    let workstream = run.workstream;
    let sync_through = run.sync_through;
    let delivered = run.context_delivered;
    let old_linked_delivery = if kiro_v3_migration {
        if let Some(linked) = run.native_session.as_deref() {
            tx.query_row(
                "SELECT delivery_cursor FROM workstream_native_sessions \
                 WHERE workstream_id = ?1 AND agent_kind = ?2 AND native_session_id = ?3",
                params![workstream, agent.as_str(), linked],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        } else {
            None
        }
    } else {
        None
    };
    tx.execute(
        "UPDATE workstream_native_sessions SET is_current = 0, updated_at = ?1 \
         WHERE workstream_id = ?2 AND agent_kind = ?3 AND native_session_id <> ?4",
        params![now, workstream, agent.as_str(), native_session_id],
    )?;
    let new_prior_delivery = tx
        .query_row(
            "SELECT delivery_cursor FROM workstream_native_sessions \
             WHERE workstream_id = ?1 AND agent_kind = ?2 AND native_session_id = ?3",
            params![workstream, agent.as_str(), native_session_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;
    let prior_delivery = match (new_prior_delivery, old_linked_delivery) {
        (Some(new_cur), Some(old_cur)) => Some(new_cur.max(old_cur)),
        (Some(cur), None) | (None, Some(cur)) => Some(cur),
        (None, None) => None,
    };
    let delivered_floor = if delivered { sync_through } else { 0 };
    let initial_delivery = if kiro_v3_migration {
        prior_delivery.map_or(delivered_floor, |cur| cur.max(delivered_floor))
    } else {
        prior_delivery.unwrap_or(delivered_floor)
    };
    tx.execute(
        "INSERT INTO workstream_native_sessions( \
             workstream_id, agent_kind, native_session_id, is_current, delivery_cursor, \
             created_at, updated_at \
         ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?5) \
         ON CONFLICT(workstream_id, agent_kind, native_session_id) DO UPDATE SET \
             is_current = 1, \
             delivery_cursor = MAX(workstream_native_sessions.delivery_cursor, excluded.delivery_cursor), \
             updated_at = excluded.updated_at",
        params![
            workstream,
            agent.as_str(),
            native_session_id,
            initial_delivery,
            now,
        ],
    )?;
    tx.execute(
        "UPDATE managed_runs SET native_session_id = ?1, sync_after = ?2, \
             native_session_linked_at = ?3 WHERE id = ?4",
        params![native_session_id, initial_delivery, now, run_id.as_bytes()],
    )?;
    Ok(true)
}

/// Bind a SessionStart to its exact run, or recover one stale Codex daemon id.
///
/// Candidate selection and linking share one writer transaction. Recovery is
/// deliberately narrow: only a missing/terminal Codex id can be replaced, and
/// only by the sole live, undelivered, never-linked run in the same repository
/// and operator bucket.
pub(crate) fn link_or_adopt_native_session(
    conn: &mut Connection,
    input: &LinkOrAdoptManagedRunSession,
    boundary: ManagedSessionBoundary,
) -> StoreResult<ManagedRunSessionLink> {
    if input.native_session_id.trim().is_empty()
        || input.cwd.trim().is_empty()
        || input
            .owner_user
            .as_deref()
            .is_some_and(|owner| ai_memory_core::IdentityKey::from_storage_key(owner).is_none())
    {
        return Ok(ManagedRunSessionLink::Refused);
    }

    let native_identity =
        match NativeSessionIdentity::parse(&input.native_session_id, &Sanitizer::builtin()) {
            Ok(id) => id,
            Err(_) => return Ok(ManagedRunSessionLink::Refused),
        };
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let supplied = ManagedRunBoundaryRow::read(&tx, input.supplied_run_id)?;

    if boundary != ManagedSessionBoundary::Other {
        let live_pin: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_runs WHERE id = ?1 \
             AND state = 'active' AND scope_by_id = 1 AND lease_expires_at > ?2)",
            params![input.supplied_run_id.as_bytes(), now],
            |row| row.get(0),
        )?;
        if !boundary.relinks(input.agent) || !live_pin {
            return Ok(ManagedRunSessionLink::Refused);
        }
    }

    let selected = match supplied {
        Some(run) if run.state == "active" => {
            let boundary_matches = run.admits(
                input.workspace_id,
                input.project_id,
                input.owner_user.as_deref(),
            ) && run
                .is_checkout(Some(&input.cwd), input.resolved_cwd.as_deref())
                && run.agent == input.agent.as_str();
            if !boundary_matches {
                tx.commit()?;
                return Ok(ManagedRunSessionLink::Refused);
            }
            (input.supplied_run_id, false)
        }
        _ if input.agent == AgentKind::Codex => {
            let mut statement = tx.prepare(
                "SELECT mr.id FROM managed_runs mr \
                 JOIN workstreams w ON w.id = mr.workstream_id \
                 WHERE w.workspace_id = ?1 AND w.project_id = ?2 AND w.cwd IN (?3, ?7) \
                   AND mr.agent_kind = ?4 AND mr.owner_user IS ?5 \
                   AND mr.state = 'active' AND mr.lease_expires_at > ?6 \
                   AND mr.context_delivered = 0 AND mr.native_session_linked_at IS NULL \
                 ORDER BY mr.started_at DESC, mr.id DESC LIMIT 2",
            )?;
            let rows = statement.query_map(
                params![
                    input.workspace_id.as_bytes(),
                    input.project_id.as_bytes(),
                    input.cwd.as_str(),
                    input.agent.as_str(),
                    input.owner_user.as_deref(),
                    now,
                    input.resolved_cwd.as_deref(),
                ],
                |row| row.get::<_, Vec<u8>>(0),
            )?;
            let candidates = rows.collect::<Result<Vec<_>, _>>()?;
            drop(statement);
            match candidates.as_slice() {
                [only] => (ManagedRunId::from_slice(only)?, true),
                [] => {
                    tx.commit()?;
                    return Ok(ManagedRunSessionLink::NoMatch);
                }
                _ => {
                    tx.commit()?;
                    return Ok(ManagedRunSessionLink::Ambiguous);
                }
            }
        }
        _ => {
            tx.commit()?;
            return Ok(ManagedRunSessionLink::NoMatch);
        }
    };

    if !link_native_session_in_transaction(
        &tx,
        selected.0,
        input.agent,
        &native_identity,
        now,
        boundary,
    )? {
        tx.commit()?;
        return Ok(ManagedRunSessionLink::Refused);
    }
    tx.commit()?;
    Ok(if selected.1 {
        ManagedRunSessionLink::Adopted(selected.0)
    } else {
        ManagedRunSessionLink::Exact(selected.0)
    })
}

/// Bind the native session a later hook event of a managed run reported.
///
/// The event's admitted scope and operator must match the run's boundary, as
/// at SessionStart: a run id alone, obtained out of band, must not let another
/// operator or another project repoint the run's current session. A boundary
/// mismatch that would change nothing (the run already holds this session) is
/// a quiet no-op rather than a refusal.
pub(crate) fn link_native_session_in_scope(
    conn: &mut Connection,
    input: &LinkManagedRunSessionInScope,
) -> StoreResult<ManagedRunSessionLink> {
    if input
        .owner_user
        .as_deref()
        .is_some_and(|owner| ai_memory_core::IdentityKey::from_storage_key(owner).is_none())
    {
        return Ok(ManagedRunSessionLink::Refused);
    }
    let native_identity =
        match NativeSessionIdentity::parse(&input.native_session_id, &Sanitizer::builtin()) {
            Ok(id) => id,
            Err(_) => return Ok(ManagedRunSessionLink::NoMatch),
        };
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    let Some(run) =
        ManagedRunBoundaryRow::read(&tx, input.run_id)?.filter(|run| run.state == "active")
    else {
        tx.commit()?;
        return Ok(ManagedRunSessionLink::NoMatch);
    };
    if !run.admits(
        input.workspace_id,
        input.project_id,
        input.owner_user.as_deref(),
    ) {
        tx.commit()?;
        return Ok(
            if run.native_session.as_deref() == Some(native_identity.as_str()) {
                ManagedRunSessionLink::NoMatch
            } else {
                ManagedRunSessionLink::Refused
            },
        );
    }
    let linked = link_native_session_in_transaction(
        &tx,
        input.run_id,
        input.agent,
        &native_identity,
        now,
        ManagedSessionBoundary::Other,
    )?;
    tx.commit()?;
    Ok(if linked {
        ManagedRunSessionLink::Exact(input.run_id)
    } else {
        ManagedRunSessionLink::NoMatch
    })
}

/// Mark the assigned synchronization packet delivered to SessionStart.
pub(crate) fn accept_context(conn: &mut Connection, run_id: ManagedRunId) -> StoreResult<bool> {
    let tx = conn.transaction()?;
    let accepted = accept_context_in_transaction(&tx, run_id, false)?;
    tx.commit()?;
    Ok(accepted)
}

pub(crate) fn claim_context_in_transaction(
    tx: &Transaction<'_>,
    run_id: ManagedRunId,
) -> StoreResult<bool> {
    accept_context_in_transaction(tx, run_id, true)
}

fn accept_context_in_transaction(
    tx: &Transaction<'_>,
    run_id: ManagedRunId,
    require_undelivered: bool,
) -> StoreResult<bool> {
    let now = Timestamp::now().as_microsecond();
    let run: Option<(Vec<u8>, String, Option<String>, i64)> = tx
        .query_row(
            "SELECT workstream_id, agent_kind, native_session_id, sync_through \
             FROM managed_runs WHERE id = ?1 AND state = 'active' \
               AND (?2 = 0 OR context_delivered = 0)",
            params![run_id.as_bytes(), i64::from(require_undelivered)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((workstream, agent, native_session, sync_through)) = run else {
        return Ok(false);
    };
    // The attach hook already renewed its run using the configured idle lease.
    tx.execute(
        "UPDATE managed_runs SET context_delivered = 1, \
             lease_expires_at = CASE WHEN lease_owner LIKE 'hook-attach:%' \
                 THEN lease_expires_at ELSE ?1 END WHERE id = ?2",
        params![now + LEASE_MICROS, run_id.as_bytes()],
    )?;
    if let Some(native_session) = native_session {
        tx.execute(
            "UPDATE workstream_native_sessions \
             SET delivery_cursor = MAX(delivery_cursor, ?1), updated_at = ?2 \
             WHERE workstream_id = ?3 AND agent_kind = ?4 \
               AND native_session_id = ?5",
            params![sync_through, now, workstream, agent, native_session],
        )?;
    }
    Ok(true)
}

/// Index one immutable source segment and close the run atomically.
pub(crate) fn finish_run(
    conn: &mut Connection,
    authority: &ManagedRunAuthority,
    input: &FinishWorkstreamRun,
) -> StoreResult<FinishedWorkstreamRun> {
    finish_run_inner(conn, authority, input, false)
}

pub(crate) fn recover_run(
    conn: &mut Connection,
    authority: &ManagedRunAuthority,
    input: &FinishWorkstreamRun,
) -> StoreResult<FinishedWorkstreamRun> {
    finish_run_inner(conn, authority, input, true)
}

fn finish_run_inner(
    conn: &mut Connection,
    authority: &ManagedRunAuthority,
    input: &FinishWorkstreamRun,
    recover_expired: bool,
) -> StoreResult<FinishedWorkstreamRun> {
    let now = Timestamp::now().as_microsecond();
    let tx = conn.transaction()?;
    authorize_run_mutation(&tx, input.run_id, authority)?;
    let run: Option<FinishRunRow> = tx
        .query_row(
            "SELECT workstream_id, agent_kind, native_session_id, state, \
                    sync_after, sync_through, context_delivered, exit_code \
             FROM managed_runs WHERE id = ?1",
            params![input.run_id.as_bytes()],
            |row| {
                Ok(FinishRunRow {
                    workstream: row.get(0)?,
                    agent_wire: row.get(1)?,
                    linked_session: row.get(2)?,
                    state: row.get(3)?,
                    sync_after: row.get(4)?,
                    sync_through: row.get(5)?,
                    context_delivered: row.get(6)?,
                    exit_code: row.get(7)?,
                })
            },
        )
        .optional()?;
    let Some(run) = run else {
        return Err(StoreError::NotFound(format!(
            "managed run {}",
            input.run_id
        )));
    };
    let FinishRunRow {
        workstream,
        agent_wire,
        linked_session,
        state,
        sync_after,
        sync_through,
        context_delivered,
        exit_code,
    } = run;
    let latest_before: i64 = tx.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM workstream_events WHERE workstream_id = ?1",
        params![workstream],
        |row| row.get(0),
    )?;
    let mut purged = HashSet::new();
    let sessions: HashSet<&str> = input
        .events
        .iter()
        .map(|event| event.native_session_id.as_str())
        .collect();
    for session in sessions {
        if crate::session_transcript::native_session_purged(&tx, &workstream, session)? {
            purged.insert(session);
        }
    }
    if state == "finished" {
        if recover_expired {
            validate_finished_recovery(
                &tx,
                &workstream,
                &agent_wire,
                linked_session.as_deref(),
                exit_code,
                input,
                &purged,
            )?;
        }
        tx.commit()?;
        return Ok(FinishedWorkstreamRun {
            imported_events: 0,
            latest_sequence: latest_before,
            session_purged: !purged.is_empty(),
        });
    }
    if state == "expired" && recover_expired {
        let superseded: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM managed_runs newer \
             JOIN managed_runs current ON current.id = ?2 \
             WHERE newer.workstream_id = ?1 AND \
               (newer.started_at > current.started_at OR \
                (newer.started_at = current.started_at AND newer.rowid > current.rowid)))",
            params![workstream, input.run_id.as_bytes()],
            |row| row.get(0),
        )?;
        if superseded {
            return Err(StoreError::InvalidState(format!(
                "managed run {} was superseded and cannot be recovered",
                input.run_id
            )));
        }
        tx.execute(
            "UPDATE managed_runs SET state = 'active', ended_at = NULL, lease_expires_at = ?1 \
             WHERE id = ?2 AND state = 'expired'",
            params![now + LEASE_MICROS, input.run_id.as_bytes()],
        )?;
    } else if state != "active" {
        return Err(StoreError::InvalidState(format!(
            "managed run {} is {state}",
            input.run_id
        )));
    }
    let agent = AgentKind::from_wire(&agent_wire);
    let native_session = input
        .native_session_id
        .as_deref()
        .or(linked_session.as_deref());

    let sanitizer = Sanitizer::builtin();
    let validate = |id: &str| {
        NativeSessionIdentity::parse(id, &sanitizer).map_err(|_| {
            StoreError::InvalidState(
                "native session identity is UNKNOWN; refusing managed binding".into(),
            )
        })
    };
    let native_identity = native_session.map(validate).transpose()?;
    let native_session = native_identity.as_ref().map(NativeSessionIdentity::as_str);
    let event_identities = input
        .events
        .iter()
        .map(|event| validate(&event.native_session_id))
        .collect::<StoreResult<Vec<_>>>()?;
    let mut latest = latest_before;
    let mut imported = 0_usize;
    for (event, event_identity) in input.events.iter().zip(event_identities) {
        if event.agent != agent {
            return Err(StoreError::InvalidState(format!(
                "event {} belongs to {}, managed run expects {}",
                event.event_id,
                event.agent.as_str(),
                agent.as_str()
            )));
        }
        if let Some(native_session) = native_session
            && event.native_session_id != native_session
        {
            return Err(StoreError::InvalidState(format!(
                "event {} belongs to native session {}, managed run expects {native_session}",
                event.event_id, event.native_session_id
            )));
        }
        if purged.contains(event.native_session_id.as_str()) {
            continue;
        }
        let existing: Option<(String, String, String)> = tx
            .query_row(
                "SELECT agent_kind, native_session_id, kind FROM workstream_events \
             WHERE workstream_id = ?1 AND event_id = ?2",
                params![workstream, event.event_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some(existing) = existing {
            // Privacy patterns and bounds can change between uploads. Replay
            // keeps the first indexed data and compares only stable identity.
            if existing.0 != event.agent.as_str()
                || existing.1 != event.native_session_id
                || existing.2 != event.kind.as_str()
            {
                return Err(StoreError::InvalidState(
                    "workstream event id reused with different identity".into(),
                ));
            }
            continue;
        }
        let (source_record_id, metadata) = scrub_workstream_provenance(
            &input.sanitizer,
            event.source_record_id.as_deref(),
            &event.metadata,
        );
        let metadata_json = serde_json::to_string(&metadata)?;
        // Store-boundary bound (defense in depth): the hook layer already
        // scrubs and caps event content, but the store is the last gate
        // before durable persistence — scrub with the caller's sanitizer and
        // then bound the free-text `content`, so a caller that ever forgets
        // cannot write unbounded prose (or a secret straddling the cap, cut
        // into an unmatched prefix, #1113) to the DB. Both ends stay: the next
        // harness resumes from how the last answer ended.
        let content = ai_memory_core::truncate_utf8_bytes_head_tail(
            &input.sanitizer.scrub(&event.content),
            WORKSTREAM_CONTENT_MAX_BYTES,
        );
        latest += 1;
        tx.execute(
            "INSERT INTO workstream_events( \
                 workstream_id, sequence, event_id, agent_kind, native_session_id, \
                 source_record_id, kind, role, content, occurred_at, metadata_json, \
                 segment_path, created_at \
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                workstream,
                latest,
                event.event_id,
                event.agent.as_str(),
                event_identity.as_str(),
                source_record_id,
                event.kind.as_str(),
                event.role,
                content,
                event.occurred_at,
                metadata_json,
                input.segment_path,
                now,
            ],
        )?;
        imported += 1;
    }

    let known_through = if context_delivered || sync_after >= sync_through {
        latest
    } else {
        0
    };
    if input.complete
        && let Some(native_session) = native_session
    {
        tx.execute(
            "UPDATE workstream_native_sessions SET is_current = 0, updated_at = ?1 \
             WHERE workstream_id = ?2 AND agent_kind = ?3 AND native_session_id <> ?4",
            params![now, workstream, agent.as_str(), native_session],
        )?;
        tx.execute(
            "INSERT INTO workstream_native_sessions( \
                 workstream_id, agent_kind, native_session_id, is_current, source_cursor, \
                 delivery_cursor, created_at, updated_at \
             ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?6) \
             ON CONFLICT(workstream_id, agent_kind, native_session_id) DO UPDATE SET \
                 is_current = 1, source_cursor = excluded.source_cursor, \
                 delivery_cursor = MAX(workstream_native_sessions.delivery_cursor, excluded.delivery_cursor), \
                 updated_at = excluded.updated_at",
            params![
                workstream,
                agent.as_str(),
                native_session,
                input.source_cursor,
                known_through,
                now,
            ],
        )?;
    } else if !input.complete
        && input.source_cursor.is_some()
        && let Some(native_session) = native_session
    {
        tx.execute(
            "INSERT INTO workstream_native_sessions( \
                 workstream_id, agent_kind, native_session_id, is_current, source_cursor, \
                 delivery_cursor, created_at, updated_at \
             ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?6) \
             ON CONFLICT(workstream_id, agent_kind, native_session_id) DO UPDATE SET \
                 source_cursor = COALESCE(excluded.source_cursor, workstream_native_sessions.source_cursor), \
                 delivery_cursor = MAX(workstream_native_sessions.delivery_cursor, excluded.delivery_cursor), \
                 updated_at = excluded.updated_at",
            params![
                workstream,
                agent.as_str(),
                native_session,
                input.source_cursor,
                known_through,
                now,
            ],
        )?;
    }
    if input.complete {
        tx.execute(
            "UPDATE managed_runs SET state = 'finished', native_session_id = COALESCE(?1, native_session_id), \
                 native_session_linked_at = CASE WHEN ?1 IS NULL OR ?1 = native_session_id \
                     THEN native_session_linked_at END, \
                 ended_at = ?2, lease_expires_at = ?2, exit_code = ?3 WHERE id = ?4",
            params![
                native_session,
                now,
                input.exit_code,
                input.run_id.as_bytes()
            ],
        )?;
    } else {
        // Polling already renewed an attached run before the incremental upload.
        tx.execute(
            "UPDATE managed_runs SET native_session_id = COALESCE(?1, native_session_id), \
                 native_session_linked_at = CASE WHEN ?1 IS NULL OR ?1 = native_session_id \
                     THEN native_session_linked_at END, \
                 lease_expires_at = CASE WHEN lease_owner LIKE 'hook-attach:%' \
                     THEN lease_expires_at ELSE MAX(lease_expires_at, ?2) END WHERE id = ?3",
            params![native_session, now + LEASE_MICROS, input.run_id.as_bytes()],
        )?;
    }
    tx.execute(
        "UPDATE workstreams SET updated_at = ?1 WHERE id = ?2",
        params![now, workstream],
    )?;
    tx.commit()?;
    Ok(FinishedWorkstreamRun {
        imported_events: imported,
        latest_sequence: latest,
        session_purged: !purged.is_empty(),
    })
}

fn validate_finished_recovery(
    tx: &Transaction<'_>,
    workstream: &[u8],
    agent_wire: &str,
    linked_session: Option<&str>,
    exit_code: Option<i32>,
    input: &FinishWorkstreamRun,
    purged: &HashSet<&str>,
) -> StoreResult<()> {
    if input.native_session_id.as_deref() != linked_session
        || (input.complete && input.exit_code != exit_code)
        || (!input.complete && (input.source_cursor.is_some() || input.exit_code.is_some()))
    {
        return Err(StoreError::InvalidState(
            "finished managed run recovery is not an exact replay".into(),
        ));
    }
    for event in &input.events {
        // A purge cleared the stored copy, so there is nothing to compare.
        if purged.contains(event.native_session_id.as_str()) {
            continue;
        }
        type StoredEvent = (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
            String,
        );
        let stored: Option<StoredEvent> = tx
            .query_row(
                "SELECT agent_kind, native_session_id, kind, source_record_id, role, content, \
                        occurred_at, metadata_json FROM workstream_events \
                 WHERE workstream_id = ?1 AND event_id = ?2",
                params![workstream, event.event_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                    ))
                },
            )
            .optional()?;
        let (source_record_id, metadata) = scrub_workstream_provenance(
            &input.sanitizer,
            event.source_record_id.as_deref(),
            &event.metadata,
        );
        let expected = (
            event.agent.as_str(),
            event.native_session_id.as_str(),
            event.kind.as_str(),
            source_record_id.as_deref(),
            event.role.as_deref(),
            ai_memory_core::truncate_utf8_bytes_head_tail(
                &event.content,
                WORKSTREAM_CONTENT_MAX_BYTES,
            ),
            event.occurred_at.as_deref(),
            serde_json::to_string(&metadata)?,
        );
        let exact = stored.as_ref().is_some_and(|stored| {
            stored.0 == expected.0
                && stored.1 == expected.1
                && stored.2 == expected.2
                && stored.3.as_deref() == expected.3
                && stored.4.as_deref() == expected.4
                && (stored.5 == expected.5
                    // Releases up to 3.7.8 kept only the start.
                    || stored.5
                        == ai_memory_core::truncate_utf8_bytes(
                            &event.content,
                            WORKSTREAM_CONTENT_MAX_BYTES,
                        ))
                && stored.6.as_deref() == expected.6
                && stored.7 == expected.7
        });
        if !exact || event.agent.as_str() != agent_wire {
            return Err(StoreError::InvalidState(
                "finished managed run recovery contains uncommitted or changed events".into(),
            ));
        }
    }
    let stored_cursor = if let Some(native_session) = linked_session {
        tx.query_row(
            "SELECT source_cursor FROM workstream_native_sessions \
             WHERE workstream_id = ?1 AND agent_kind = ?2 AND native_session_id = ?3",
            params![workstream, agent_wire, native_session],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::InvalidState(
                "finished managed run recovery has no durable native session".into(),
            )
        })?
    } else {
        None
    };
    if input.complete && stored_cursor != input.source_cursor {
        return Err(StoreError::InvalidState(
            "finished managed run recovery cannot advance its source cursor".into(),
        ));
    }
    Ok(())
}

/// Reader-side managed-run status.
/// The other project holding `native_session_id` for this run's harness and
/// owner, if any (see [`NativeSessionHolder`]).
pub(crate) fn native_session_holder(
    conn: &Connection,
    run_id: ManagedRunId,
    native_session_id: &str,
) -> StoreResult<Option<NativeSessionHolder>> {
    let session_id = ai_memory_core::SessionId::from_native(native_session_id);
    conn.query_row(
        "SELECT ws.name, p.name, p.id, rp.name, rp.id, rws.name, NULLIF(rp.legacy_name, ''), \
                (SELECT COUNT(*) FROM sessions WHERE project_id = rp.id), \
                (SELECT COUNT(*) FROM pages WHERE project_id = rp.id) \
         FROM managed_runs mr \
         JOIN workstreams w ON w.id = mr.workstream_id \
         JOIN projects rp ON rp.id = w.project_id \
         JOIN workspaces rws ON rws.id = w.workspace_id \
         JOIN sessions s ON s.id = ?2 \
         JOIN projects p ON p.id = s.project_id \
         JOIN workspaces ws ON ws.id = s.workspace_id \
         WHERE mr.id = ?1 AND s.agent_kind = mr.agent_kind \
           AND s.actor_user IS mr.owner_user \
           AND (s.workspace_id <> w.workspace_id OR s.project_id <> w.project_id)",
        params![run_id.as_bytes(), session_id.as_bytes()],
        |row| {
            Ok((
                (
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ),
                (
                    row.get::<_, String>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ),
                (row.get::<_, i64>(7)?, row.get::<_, i64>(8)?),
            ))
        },
    )
    .optional()?
    .map(
        |(
            (workspace, project, project_id),
            (run_project, run_project_id, run_workspace, run_legacy_name),
            (run_sessions, run_pages),
        )| {
            Ok(NativeSessionHolder {
                workspace,
                project,
                project_id: ProjectId::from_slice(&project_id)?,
                run_project,
                run_project_id: ProjectId::from_slice(&run_project_id)?,
                run_workspace,
                run_legacy_name,
                run_sessions: u64::try_from(run_sessions).unwrap_or(0),
                run_pages: u64::try_from(run_pages).unwrap_or(0),
            })
        },
    )
    .transpose()
}

pub(crate) fn run_status(
    conn: &Connection,
    run_id: ManagedRunId,
) -> StoreResult<Option<StoredManagedRunStatus>> {
    let row = conn
        .query_row(
            "SELECT workstream_id, agent_kind, native_session_id, \
             native_session_linked_at IS NOT NULL, context_delivered, state \
             FROM managed_runs WHERE id = ?1",
            params![run_id.as_bytes()],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    row.map(
        |(
            workstream,
            agent,
            native_session_id,
            native_session_linked,
            context_delivered,
            state,
        )| {
            Ok(StoredManagedRunStatus {
                run_id,
                workstream_id: WorkstreamId::from_slice(&workstream)?,
                agent: AgentKind::from_wire(&agent),
                native_session_id,
                native_session_linked,
                context_delivered,
                state,
            })
        },
    )
    .transpose()
}

/// List recent workstreams selectable from one exact repository/worktree.
pub(crate) fn list_recent(
    conn: &Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    repo_fingerprint: &str,
    worktree_fingerprint: &str,
    limit: usize,
    offset: usize,
) -> StoreResult<Vec<StoredWorkstreamSummary>> {
    let limit = i64::try_from(limit.clamp(1, 100)).unwrap_or(100);
    let offset = i64::try_from(offset).unwrap_or(i64::MAX);
    let mut statement = conn.prepare(
        "WITH scoped AS ( \
             SELECT id, name, created_at, selected_at, updated_at \
             FROM workstreams \
             WHERE workspace_id = ?1 AND project_id = ?2 \
               AND repo_fingerprint = ?3 AND worktree_fingerprint = ?4 \
         ), current_workstream AS ( \
             SELECT id FROM scoped ORDER BY selected_at DESC, id DESC LIMIT 1 \
         ), recent AS ( \
             SELECT scoped.id, scoped.name, scoped.created_at, scoped.updated_at, \
                    EXISTS(SELECT 1 FROM current_workstream \
                           WHERE current_workstream.id = scoped.id) AS is_current \
             FROM scoped \
              ORDER BY is_current DESC, scoped.updated_at DESC, scoped.id DESC LIMIT ?5 OFFSET ?6 \
         ) \
         SELECT recent.id, recent.name, recent.created_at, recent.updated_at, \
                recent.is_current, native.agent_kind \
         FROM recent \
         LEFT JOIN workstream_native_sessions native \
           ON native.workstream_id = recent.id AND native.is_current = 1 \
          ORDER BY recent.is_current DESC, recent.updated_at DESC, recent.id DESC, \
                  native.updated_at DESC, native.agent_kind ASC",
    )?;
    let rows = statement.query_map(
        params![
            workspace_id.as_bytes(),
            project_id.as_bytes(),
            repo_fingerprint,
            worktree_fingerprint,
            limit,
            offset,
        ],
        |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        },
    )?;

    let mut summaries: Vec<StoredWorkstreamSummary> = Vec::new();
    for row in rows {
        let (raw_id, name, created_at, last_active_at, current, agent) = row?;
        let workstream_id = WorkstreamId::from_slice(&raw_id)?;
        let is_new = summaries
            .last()
            .is_none_or(|summary| summary.workstream_id != workstream_id);
        if is_new {
            summaries.push(StoredWorkstreamSummary {
                workstream_id,
                name,
                created_at,
                last_active_at,
                current,
                linked_harnesses: Vec::new(),
            });
        }
        if let Some(agent) = agent
            && let Some(summary) = summaries.last_mut()
        {
            summary.linked_harnesses.push(AgentKind::from_wire(&agent));
        }
    }
    Ok(summaries)
}

/// Migrate any legacy remote-seeded workstreams to canonical fingerprints and
/// list recent workstreams for that checkout inside one transaction (#2423).
#[allow(clippy::too_many_arguments)]
pub(crate) fn list_recent_migrating(
    conn: &mut Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
    repo_fingerprint: &str,
    worktree_fingerprint: &str,
    legacy: Option<&LegacyWorkstreamFingerprints>,
    limit: usize,
    offset: usize,
) -> StoreResult<Vec<StoredWorkstreamSummary>> {
    let tx = conn.transaction()?;
    rekey_legacy_workstreams(
        &tx,
        workspace_id,
        project_id,
        repo_fingerprint,
        worktree_fingerprint,
        legacy,
    )?;
    let summaries = list_recent(
        &tx,
        workspace_id,
        project_id,
        repo_fingerprint,
        worktree_fingerprint,
        limit,
        offset,
    )?;
    tx.commit()?;
    Ok(summaries)
}

/// List managed workstreams across every scope for the root/operator console.
///
/// The page is selected before current harness links are joined, so a
/// workstream with several linked harnesses still consumes exactly one slot.
/// Status ordering puts live and interrupted work ahead of completed and empty
/// ledgers. The caller supplies `now_us` so stale-lease classification is
/// deterministic in tests and does not mutate persisted run state.
pub(crate) fn list_operational(
    conn: &Connection,
    limit: usize,
    offset: usize,
    now_us: i64,
) -> StoreResult<Vec<OperationalWorkstreamSummary>> {
    let limit = i64::try_from(limit.clamp(1, 101)).unwrap_or(101);
    let offset = i64::try_from(offset).unwrap_or(i64::MAX);
    let mut statement = conn.prepare(
        "WITH latest_runs AS ( \
             SELECT id, workstream_id, agent_kind, state, lease_expires_at, \
                    started_at, ended_at, exit_code, \
                    ROW_NUMBER() OVER ( \
                        PARTITION BY workstream_id ORDER BY started_at DESC, id DESC \
                    ) AS row_num \
             FROM managed_runs \
         ), event_totals AS ( \
             SELECT workstream_id, COUNT(*) AS event_count \
             FROM workstream_events GROUP BY workstream_id \
         ), selected AS ( \
             SELECT w.id, ws.name AS workspace_name, p.name AS project_name, \
                    w.name, w.updated_at, lr.id AS run_id, \
                    lr.agent_kind, lr.state, lr.lease_expires_at, \
                    lr.started_at, lr.ended_at, lr.exit_code, \
                    COALESCE(events.event_count, 0) AS event_count, \
                    CASE \
                      WHEN lr.state = 'active' AND lr.lease_expires_at > ?1 THEN 0 \
                      WHEN lr.state = 'expired' \
                        OR (lr.state = 'active' AND lr.lease_expires_at <= ?1) \
                        OR (lr.state = 'finished' AND lr.exit_code IS NOT 0) THEN 1 \
                      WHEN COALESCE(events.event_count, 0) > 0 THEN 2 \
                      ELSE 3 \
                    END AS attention \
             FROM workstreams w \
             JOIN workspaces ws ON ws.id = w.workspace_id \
             JOIN projects p ON p.id = w.project_id \
             LEFT JOIN latest_runs lr \
               ON lr.workstream_id = w.id AND lr.row_num = 1 \
             LEFT JOIN event_totals events ON events.workstream_id = w.id \
             ORDER BY attention ASC, w.updated_at DESC, w.id DESC \
             LIMIT ?2 OFFSET ?3 \
         ) \
         SELECT selected.id, selected.workspace_name, selected.project_name, \
                selected.name, selected.updated_at, selected.run_id, \
                selected.agent_kind, selected.state, selected.lease_expires_at, \
                selected.started_at, selected.ended_at, selected.exit_code, \
                selected.event_count, native.agent_kind \
         FROM selected \
         LEFT JOIN workstream_native_sessions native \
           ON native.workstream_id = selected.id AND native.is_current = 1 \
         ORDER BY selected.attention ASC, selected.updated_at DESC, selected.id DESC, \
                  native.updated_at DESC, native.agent_kind ASC",
    )?;
    let rows = statement.query_map(params![now_us, limit, offset], |row| {
        Ok((
            row.get::<_, Vec<u8>>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, Option<Vec<u8>>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, Option<String>>(7)?,
            row.get::<_, Option<i64>>(8)?,
            row.get::<_, Option<i64>>(9)?,
            row.get::<_, Option<i64>>(10)?,
            row.get::<_, Option<i32>>(11)?,
            row.get::<_, u64>(12)?,
            row.get::<_, Option<String>>(13)?,
        ))
    })?;

    let mut summaries: Vec<OperationalWorkstreamSummary> = Vec::new();
    for row in rows {
        let (
            raw_id,
            workspace_name,
            project_name,
            name,
            last_active_at,
            raw_run_id,
            latest_agent,
            run_state,
            lease_expires_at,
            latest_started_at,
            latest_ended_at,
            exit_code,
            event_count,
            linked_agent,
        ) = row?;
        let workstream_id = WorkstreamId::from_slice(&raw_id)?;
        if summaries
            .last()
            .is_none_or(|summary| summary.workstream_id != workstream_id)
        {
            let latest_run_id = raw_run_id
                .as_deref()
                .map(ManagedRunId::from_slice)
                .transpose()?;
            summaries.push(OperationalWorkstreamSummary {
                workstream_id,
                workspace_name,
                project_name,
                name,
                status: operational_status(
                    run_state.as_deref(),
                    lease_expires_at,
                    exit_code,
                    event_count,
                    now_us,
                ),
                latest_run_id,
                latest_agent: latest_agent.as_deref().map(AgentKind::from_wire),
                event_count,
                linked_harnesses: Vec::new(),
                last_active_at,
                latest_started_at,
                latest_ended_at,
            });
        }
        if let Some(agent) = linked_agent
            && let Some(summary) = summaries.last_mut()
        {
            summary.linked_harnesses.push(AgentKind::from_wire(&agent));
        }
    }
    Ok(summaries)
}

/// Retitle one checkout-local workstream.
///
/// Names are metadata: `workstream_events`, `managed_runs`, and
/// `workstream_native_sessions` all key on `workstreams.id`, so a rename is a
/// single-row update with nothing to cascade. `selected_at` and `updated_at`
/// are deliberately left alone — relabelling is not activity, and bumping
/// either would reorder the discovery listing (and, for `selected_at`, change
/// which workstream a bare `ai-memory run` resumes) as a side effect of
/// fixing a typo.
///
/// A rename onto the workstream's own current name succeeds without writing,
/// so a repeated command is not an error. A rename onto a name another
/// workstream in the same checkout already holds is refused before the
/// update, turning the `UNIQUE` constraint into a named error rather than a
/// bare SQLite failure.
pub(crate) fn rename_with_legacy(
    conn: &mut Connection,
    input: &RenameWorkstream,
    legacy: Option<&LegacyWorkstreamFingerprints>,
) -> StoreResult<RenamedWorkstream> {
    validate_workstream_name(&input.new_name)?;
    let new_name = input.new_name.trim();
    let tx = conn.transaction()?;
    rekey_legacy_workstreams(
        &tx,
        input.workspace_id,
        input.project_id,
        &input.repo_fingerprint,
        &input.worktree_fingerprint,
        legacy,
    )?;
    let found = match &input.selector {
        WorkstreamSelector::Name(name) => tx
            .query_row(
                "SELECT id, name FROM workstreams \
                 WHERE workspace_id = ?1 AND project_id = ?2 \
                   AND repo_fingerprint = ?3 AND worktree_fingerprint = ?4 AND name = ?5",
                params![
                    input.workspace_id.as_bytes(),
                    input.project_id.as_bytes(),
                    input.repo_fingerprint,
                    input.worktree_fingerprint,
                    name,
                ],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?,
        // The scope predicate stays on the id lookup too: `workstreams.id` is
        // globally unique, so without it a caller holding an id from another
        // checkout could retitle a workstream their request never named.
        WorkstreamSelector::Id(id) => tx
            .query_row(
                "SELECT id, name FROM workstreams \
                 WHERE id = ?1 AND workspace_id = ?2 AND project_id = ?3 \
                   AND repo_fingerprint = ?4 AND worktree_fingerprint = ?5",
                params![
                    id.as_bytes(),
                    input.workspace_id.as_bytes(),
                    input.project_id.as_bytes(),
                    input.repo_fingerprint,
                    input.worktree_fingerprint,
                ],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?,
    };
    let (id_bytes, current_name) = found.ok_or_else(|| {
        StoreError::NotFound(match &input.selector {
            WorkstreamSelector::Name(name) => format!("managed workstream '{name}'"),
            WorkstreamSelector::Id(id) => format!("managed workstream {id}"),
        })
    })?;
    let workstream_id = WorkstreamId::from_slice(&id_bytes)?;
    if current_name == new_name {
        tx.commit()?;
        return Ok(RenamedWorkstream {
            workstream_id,
            from: current_name.clone(),
            to: current_name,
        });
    }
    let taken: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM workstreams \
         WHERE workspace_id = ?1 AND project_id = ?2 \
           AND repo_fingerprint = ?3 AND worktree_fingerprint = ?4 \
           AND name = ?5 AND id IS NOT ?6)",
        params![
            input.workspace_id.as_bytes(),
            input.project_id.as_bytes(),
            input.repo_fingerprint,
            input.worktree_fingerprint,
            new_name,
            workstream_id.as_bytes(),
        ],
        |row| row.get(0),
    )?;
    if taken {
        return Err(StoreError::WorkstreamNameTaken(new_name.to_string()));
    }
    tx.execute(
        "UPDATE workstreams SET name = ?1 WHERE id = ?2",
        params![new_name, workstream_id.as_bytes()],
    )?;
    tx.commit()?;
    Ok(RenamedWorkstream {
        workstream_id,
        from: current_name,
        to: new_name.to_string(),
    })
}

/// Reader-side context range assigned to one managed run.
pub(crate) fn run_context(
    conn: &Connection,
    run_id: ManagedRunId,
    max_events: usize,
) -> StoreResult<Option<ManagedRunContext>> {
    let row = conn
        .query_row(
            "SELECT mr.workstream_id, w.name, mr.agent_kind, mr.native_session_id, \
                    mr.sync_after, mr.sync_through, mr.context_delivered, \
                    mr.previous_agent_kind, mr.previous_native_session_id \
             FROM managed_runs mr JOIN workstreams w ON w.id = mr.workstream_id \
             WHERE mr.id = ?1 AND mr.state = 'active'",
            params![run_id.as_bytes()],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, bool>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((
        workstream,
        name,
        agent,
        native,
        after,
        through,
        delivered,
        previous_agent,
        previous_native,
    )) = row
    else {
        return Ok(None);
    };
    let previous_native_session =
        previous_agent
            .zip(previous_native)
            .map(|(agent, native_session_id)| ManagedNativeSessionReference {
                agent: AgentKind::from_wire(&agent),
                native_session_id,
            });
    let workstream_id = WorkstreamId::from_slice(&workstream)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT sequence, event_id, agent_kind, native_session_id, kind, role, content, occurred_at \
         FROM workstream_events \
         WHERE workstream_id = ?1 AND sequence > ?2 AND sequence <= ?3 AND {EVENT_HAS_TEXT} \
         ORDER BY sequence DESC LIMIT ?4"
    ))?;
    let rows = stmt.query_map(
        params![
            workstream,
            after,
            through,
            i64::try_from(max_events).unwrap_or(i64::MAX)
        ],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        },
    )?;
    let mut events = Vec::new();
    for row in rows {
        let (sequence, event_id, agent, native_session_id, kind, role, content, occurred_at) = row?;
        events.push(WorkstreamEvent {
            sequence,
            event_id,
            agent: AgentKind::from_wire(&agent),
            native_session_id,
            source_record_id: None,
            metadata: serde_json::Value::Null,
            kind: WorkstreamEventKind::from_str(&kind)?,
            role,
            content,
            occurred_at,
        });
    }
    events.reverse();
    Ok(Some(ManagedRunContext {
        run_id,
        workstream_id,
        workstream_name: name,
        agent: AgentKind::from_wire(&agent),
        native_session_id: native,
        previous_native_session,
        sync_after: after,
        sync_through: through,
        context_delivered: delivered,
        events,
    }))
}

/// Search or tail the portable ledger for explicit managed-session recovery.
pub(crate) fn search_events(
    conn: &Connection,
    workstream_id: WorkstreamId,
    query: &str,
    limit: usize,
    stopwords: &crate::fts_query::FtsStopwords,
    sanitizer: &Sanitizer,
) -> StoreResult<Vec<WorkstreamEvent>> {
    let limit = i64::try_from(limit.clamp(1, 100)).unwrap_or(100);
    let free_text = strip_column_prefixes(query);
    let fts_query = crate::prepare_fts5_query(&free_text, stopwords);
    let sql = if fts_query.is_empty() {
        &format!(
            "SELECT sequence, event_id, agent_kind, native_session_id, kind, role, content, occurred_at, \
                    source_record_id, metadata_json \
             FROM workstream_events WHERE workstream_id = ?1 AND {EVENT_HAS_TEXT} \
             ORDER BY sequence DESC LIMIT ?2"
        )
    } else {
        "SELECT e.sequence, e.event_id, e.agent_kind, e.native_session_id, e.kind, \
                e.role, e.content, e.occurred_at, e.source_record_id, e.metadata_json \
         FROM workstream_events_fts f \
         JOIN workstream_events e ON e.rowid = f.rowid \
         WHERE workstream_events_fts MATCH ?2 AND e.workstream_id = ?1 \
         ORDER BY f.rank LIMIT ?3"
    };
    let mut statement = conn.prepare(sql)?;
    let mut events = Vec::new();
    if fts_query.is_empty() {
        let rows = statement.query_map(params![workstream_id.as_bytes(), limit], read_event_row)?;
        for row in rows {
            events.push(stored_event(row?, sanitizer)?);
        }
    } else {
        let rows = statement.query_map(
            params![workstream_id.as_bytes(), fts_query, limit],
            read_event_row,
        )?;
        for row in rows {
            events.push(stored_event(row?, sanitizer)?);
        }
    }
    Ok(events)
}

/// Return the page of events strictly older than `before_sequence`, newest
/// first, without a text query.
pub(crate) fn events_before(
    conn: &Connection,
    workstream_id: WorkstreamId,
    before_sequence: i64,
    limit: usize,
    sanitizer: &Sanitizer,
) -> StoreResult<Vec<WorkstreamEvent>> {
    let limit = i64::try_from(limit.clamp(1, 100)).unwrap_or(100);
    let mut statement = conn.prepare(&format!(
        "SELECT sequence, event_id, agent_kind, native_session_id, kind, role, content, occurred_at, \
                source_record_id, metadata_json \
         FROM workstream_events WHERE workstream_id = ?1 AND sequence < ?2 AND {EVENT_HAS_TEXT} \
         ORDER BY sequence DESC LIMIT ?3"
    ))?;
    let rows = statement.query_map(
        params![workstream_id.as_bytes(), before_sequence, limit],
        read_event_row,
    )?;
    let mut events = Vec::new();
    for row in rows {
        events.push(stored_event(row?, sanitizer)?);
    }
    Ok(events)
}

/// Drop the `title:` / `body:` / `content:` column prefixes the search
/// surface accepts: the ledger's FTS table has only a `content` column, so a
/// kept `title:` would fail with "no such column". Only a prefix that starts
/// a word is a column filter; `subtitle:` or `somebody:` keeps its text. FTS5
/// matches column names case-insensitively and allows whitespace before the
/// colon, so `TITLE :` is a filter too.
fn strip_column_prefixes(query: &str) -> String {
    const COLUMNS: [&str; 3] = ["title", "body", "content"];
    let mut out = String::with_capacity(query.len());
    let mut rest = query;
    let mut prev: Option<char> = None;
    while let Some(c) = rest.chars().next() {
        // A label inside a phrase is searchable text. Copy each pair of
        // quotes together so doubled quotes keep the next fragment literal.
        if let Some(phrase) = rest.strip_prefix('"')
            && let Some(end) = phrase.find('"')
        {
            let (quoted, tail) = rest.split_at(end + 2);
            out.push_str(quoted);
            rest = tail;
            prev = Some('"');
            continue;
        }
        let starts_word = prev.is_none_or(|p| !(p.is_alphanumeric() || p == '_' || p == '/'));
        let filter_end = COLUMNS.iter().find_map(|column| {
            let name = rest.get(..column.len())?;
            let after = rest[column.len()..].trim_start();
            (name.eq_ignore_ascii_case(column) && after.starts_with(':'))
                .then(|| rest.len() - after.len() + 1)
        });
        if starts_word && let Some(end) = filter_end {
            rest = &rest[end..];
            prev = Some(':');
            continue;
        }
        out.push(c);
        prev = Some(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

type EventRow = (
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    String,
);

fn read_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EventRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
    ))
}

fn stored_event(row: EventRow, sanitizer: &Sanitizer) -> StoreResult<WorkstreamEvent> {
    let (
        sequence,
        event_id,
        agent,
        native_session_id,
        kind,
        role,
        content,
        occurred_at,
        source,
        metadata,
    ) = row;
    // Oversized or malformed legacy dumps carry no trusted correlation data.
    let metadata = if metadata.len() <= 16 * 1024 {
        serde_json::from_str(&metadata).unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    };
    let (source_record_id, metadata) =
        scrub_workstream_provenance(sanitizer, source.as_deref(), &metadata);
    Ok(WorkstreamEvent {
        sequence,
        event_id,
        agent: AgentKind::from_wire(&agent),
        native_session_id: NativeSessionIdentity::project(&native_session_id, sanitizer),
        source_record_id,
        metadata,
        kind: WorkstreamEventKind::from_str(&kind)?,
        role,
        content,
        occurred_at,
    })
}

#[cfg(test)]
mod tests {
    use super::{WorkstreamOperationalStatus, operational_status, strip_column_prefixes};

    #[test]
    fn column_prefixes_are_stripped_only_at_word_starts() {
        assert_eq!(strip_column_prefixes("title:zebra"), "zebra");
        assert_eq!(strip_column_prefixes("body:a content:b"), "a b");
        assert_eq!(strip_column_prefixes("(title:a OR -body:b)"), "(a OR -b)");
        assert_eq!(
            strip_column_prefixes("subtitle:rendering"),
            "subtitle:rendering"
        );
        assert_eq!(strip_column_prefixes("somebody: help"), "somebody: help");
        assert_eq!(
            strip_column_prefixes("TITLE:(deploy OR rollback)"),
            "(deploy OR rollback)"
        );
        assert_eq!(strip_column_prefixes("title :(a OR b)"), "(a OR b)");
        assert_eq!(strip_column_prefixes("Body : x"), " x");
        assert_eq!(strip_column_prefixes("titles: x"), "titles: x");
        assert_eq!(
            strip_column_prefixes("café_title:x a/body:y"),
            "café_title:x a/body:y"
        );
        assert_eq!(strip_column_prefixes("título:x"), "título:x");
        assert_eq!(
            strip_column_prefixes(r#"content:"log ""Body : 測試"" title:x" OR body:done"#),
            r#""log ""Body : 測試"" title:x" OR done"#
        );
    }

    #[test]
    fn operational_status_uses_only_trusted_lifecycle_fields() {
        use WorkstreamOperationalStatus::{Active, Completed, Empty, Interrupted};

        assert_eq!(
            operational_status(Some("active"), Some(11), None, 0, 10),
            Active
        );
        assert_eq!(
            operational_status(Some("active"), Some(10), None, 9, 10),
            Interrupted
        );
        assert_eq!(
            operational_status(Some("expired"), Some(99), Some(0), 9, 10),
            Interrupted
        );
        assert_eq!(
            operational_status(Some("finished"), Some(0), None, 9, 10),
            Interrupted
        );
        assert_eq!(
            operational_status(Some("finished"), Some(0), Some(2), 9, 10),
            Interrupted
        );
        assert_eq!(
            operational_status(Some("finished"), Some(0), Some(0), 9, 10),
            Completed
        );
        assert_eq!(
            operational_status(Some("finished"), Some(0), Some(0), 0, 10),
            Empty
        );
        assert_eq!(operational_status(None, None, None, 3, 10), Completed);
        assert_eq!(operational_status(None, None, None, 0, 10), Empty);
    }
}
