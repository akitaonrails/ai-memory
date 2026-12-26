//! Core domain types and errors for ai-memory.
//!
//! This crate is the closure of the project's vocabulary: identifiers, agent
//! kinds, the workspace-wide error type, and the privacy strip (which is
//! pure-compute, no IO). Nothing in here performs I/O, which keeps it
//! trivially unit-testable and free of platform concerns.

pub mod active_project;
pub mod actor;
pub mod agent_backup;
pub mod auto_improve_approval;
pub mod compaction_recap;
pub mod error;
pub mod excerpt;
pub mod fix_lines;
pub mod handoff;
pub mod hex;
pub use hex::lower_hex;
pub mod ingest_metrics;
pub use ingest_metrics::{FilePathOutcome, IngestMetrics, IngestMetricsSnapshot};
pub mod i18n;
pub mod ids;
pub mod latency;
pub use latency::{LATENCY_BUCKET_BOUNDS_US, LatencyHistogram, LatencySnapshot, LatencyTimer};
pub mod log_ledger;
pub mod message;
pub mod observation;
pub mod okf;
pub mod page;
pub mod profile;
pub mod redaction;
pub mod repository_identity;
pub use repository_identity::{MARKER_FILENAME, MARKER_FILENAMES};
pub mod routing_skills;
pub mod scaffolding;
pub use scaffolding::{
    is_codex_memory_agent_cwd, looks_like_codex_generated_prompt, looks_like_codex_instructions,
    looks_like_codex_memory_agent_prompt, looks_like_machine_turn, looks_like_markup_block,
    looks_like_scaffolding,
};
pub mod routing_snippet;
pub mod sanitize;
pub mod slots;
pub mod trust;
pub mod user;
mod workstream;

/// Default workspace name used by the single-workspace v1 flow.
pub const DEFAULT_WORKSPACE_NAME: &str = "default";

/// Defensive project fallback used only when no cwd/project is available.
pub const DEFAULT_PROJECT_NAME: &str = "scratch";

/// Reserved project holding user/team-level standing context — technology
/// preferences, code style, durable decisions that every project should
/// inherit (issue #154). Lives in [`DEFAULT_WORKSPACE_NAME`]. Default
/// `memory_query` reads union this scope with the current project; it is
/// written only through explicit `scope: "global"` requests. The leading
/// underscore follows the wiki's reserved-name convention (`_meta.md`,
/// `_pending/`, `_lint/`) and the hook router refuses to auto-attribute
/// event capture to it.
pub const GLOBAL_SCOPE_PROJECT: &str = "_global";

pub use active_project::{
    ActiveProject, ActiveProjectLookup, ActiveProjectMode, ActorKey, DEFAULT_MAX_ENTRIES,
    DEFAULT_PER_KEY_TTL, MidSessionRouting, ReadPointer,
};
pub use actor::{
    ActorContext, AuthLevel, AuthorizedViewer, AuthzError, Capability, IdentityKey,
    LegacyBrowserAuth, OwnerFilter, PasswordChangeRequired, SKIP_ADMISSION_CHAIN_HEADER,
    owner_identity, owner_stamp, parse_skip_admission_chain, skip_admission_chain_for,
};
pub use agent_backup::{
    AGENT_BACKUP_SCHEMA_VERSION, AgentAssetKind, AgentAssetScope, AgentBackupEntry,
    AgentBackupManifest, HostInfo,
};
pub use auto_improve_approval::{
    auto_improve_approval_policy, auto_improve_prefixes_active, auto_improve_requires_approval,
};
pub use error::{MemoryError, MemoryResult};
pub use handoff::{
    Handoff, HandoffAcceptance, HandoffContent, HandoffLifecycle, HandoffMetadata, HandoffOrigin,
    HandoffScope, HandoffState, NewHandoff,
};
pub use ids::{
    AgentKind, ApiCredentialId, AutoImproveProposalId, AutoImproveRunId, EntityId, HandoffId,
    ManagedRunId, MessageId, ObservationId, PageFeedbackId, PageId, PagePath, ProjectId, SessionId,
    UserId, WorkspaceId, WorkstreamId, is_dos_device_name, is_git_reserved_component,
    portable_page_key,
};
pub use message::{
    AgentMessage, DEFAULT_INBOX_CAPACITY, ENVIRONMENT_LABEL_MAX_LEN, EnvironmentLabel,
    INBOX_CAPACITY_CEILING, InboxUsage, InboxUsageWarning, MessageBox, MessageClaim, MessageIntent,
    MessageNature, MessageOrigin, MessageState, NewAgentMessage, UNTRUSTED_MESSAGE_NOTICE,
    parse_message_expires_at,
};
pub use observation::{
    FAILED_TOOL_OUTCOME_LINE, FILE_PATH_MAX_CHARS, NewObservation, NewSession, NewSessionUsage,
    Observation, ObservationKind, SessionDisplayName, SessionLineage, SessionOrigin,
    TOOL_BODY_HEADER_MAX_CHARS, TOOL_BODY_SEPARATOR, TOOL_OUTCOME_LINE_PREFIX, TokenCall,
    TokenCallContext, TokenToolRef, TokenToolRelation, valid_file_path_key,
};
pub use page::{
    FeedbackKind, LinkTarget, MAX_ENTITIES_PER_PAGE, MAX_ENTITY_LEN, MAX_PAGE_SOURCE_PATH_LEN,
    NewPage, Page, PageEvidence, PageEvidenceKind, PageSource, Relation, SourceObservations, Tier,
    frontmatter_entity_names, normalize_entities, normalize_entity, parse_expires_at_instant,
};
pub use redaction::{RedactionTarget, SecretNeedle, SecretNeedleError};
pub use routing_snippet::{
    COMPACT_SNIPPET_BODY, MARKER_END, MARKER_START, SNIPPET_BODY, compact_block,
    find_managed_block, find_marker_line, full_block,
};
pub use sanitize::{
    AllowTextError, ExemptionReport, MAX_ALLOW_TEXT_BYTES, MAX_ALLOW_TEXT_ENTRIES,
    MIN_ALLOW_TEXT_BYTES, MIN_ALLOW_TEXT_CHARS, OBSERVATION_BODY_MAX_BYTES, SanitizeConfig,
    Sanitized, Sanitizer, strip_atx_heading, truncate_for_title, truncate_utf8_bytes,
    truncate_utf8_bytes_head_tail, truncate_utf8_bytes_head_tail_around, validate_allow_text,
};
pub use slots::{
    SLOT_PREFIX, SlotPlacement, SlotVisibility, is_slot_named, is_slot_path, slot_owner,
    slot_placement,
};
pub use trust::TrustClass;
pub use user::{
    ApiCredential, EXTERNAL_API_KEY_PREFIX, MAX_EMAIL_LEN, MAX_HUMAN_PASSWORD_BYTES,
    MAX_USERNAME_LEN, MIN_HUMAN_PASSWORD_BYTES, NATIVE_API_KEY_PREFIX, NewUser,
    OAUTH_ACCESS_TOKEN_PREFIX, OAUTH_CODE_PREFIX, OAUTH_REFRESH_TOKEN_PREFIX,
    SESSION_SECRET_PREFIX, User, UserRole, normalize_user_email, normalize_user_name,
    validate_email, validate_human_password, validate_username,
};
pub use workstream::{
    AttachedSessionState, CancelManagedRunsByLeaseRequest, CancelManagedRunsByLeaseResponse,
    FinishManagedRunRequest, FinishManagedRunResponse, LinkManagedRunRequest,
    ListManagedWorkstreamsRequest, MANAGED_WORKSTREAM_PACKET_MARKER, ManagedNativeSessionReference,
    ManagedProjectCandidatesRequest, ManagedProjectCandidatesResponse, ManagedProjectScope,
    ManagedRunContextResponse, ManagedRunStatus, ManagedWorkstreamSummary, NativeSessionIdentity,
    NewWorkstreamEvent, PollAttachedSessionResponse, PrepareManagedRunRequest,
    PrepareManagedRunResponse, RenameManagedWorkstreamRequest, RenamedManagedWorkstream,
    UNTRUSTED_MEMORY_NOTICE, WorkstreamCheckpoint, WorkstreamEvent, WorkstreamEventKind,
    scrub_workstream_provenance,
};
