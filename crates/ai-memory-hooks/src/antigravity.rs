//! Antigravity lifecycle hook output extraction, enrichment and prompt
//! recovery.
//!
//! Antigravity CLI's native `PostToolUse` event payload carries invocation
//! metadata (`toolCall`, `conversationId`, `stepIdx`, `artifactDirectoryPath`)
//! but omits command/tool stdout and stderr from the event JSON itself.
//! Instead, the CLI writes step execution logs to:
//! `<artifactDirectoryPath>/.system_generated/steps/<stepIdx>/output.txt`.
//!
//! This module resolves and reads that output file for output-eligible tools
//! (e.g. `run_command`, `view_file`, `list_dir`, etc.) while strictly
//! preserving the code extraction behavior for file-editing tools (`write_to_file`,
//! `replace_file_content`, etc.), which extract actual code changes from `args`.
//!
//! Even when newer Antigravity hook payloads include `lastUserInput`, live
//! capture deliberately reads prompts exclusively from the conversation's
//! `transcriptPath` rather than `lastUserInput`. [`antigravity_transcript_path`]
//! and [`read_transcript_prompts`] recover the `USER_INPUT` steps keyed by
//! `step_index` (preserving `operator_authored` `[profile]` provenance and
//! per-step deduplication, #2164, #2523), with the same file safety as
//! `output.txt` plus containment under the conversation's own
//! `brain/<conversationId>/` directory. The transcript format is undocumented,
//! so parsing is defensive.
//! [`stop_is_turn_checkpoint`] reads the `Stop` payload the server uses to
//! publish a turn checkpoint. Hook reference:
//! <https://antigravity.google/docs/hooks/>.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

use ai_memory_core::{
    OBSERVATION_BODY_MAX_BYTES, Sanitizer, lower_hex, truncate_utf8_bytes_head_tail,
};
use serde::{Deserialize, Serialize};

use crate::assistant_capture::ASSISTANT_MESSAGE_MAX_INPUT_BYTES;
use crate::payload::HookEvent;

/// Maximum number of bytes read from Antigravity's `output.txt`.
/// Matches the standard tool excerpt upper bound (2 KB) so spooled events
/// remain compact and within bounded limits.
pub const MAX_ANTIGRAVITY_OUTPUT_BYTES: usize = 2048;

/// Check if a tool is eligible for output extraction from `output.txt`.
///
/// Whitelist rationale:
/// - Tools like `run_command`, `view_file` / `read_file`, and search tools
///   produce valuable execution logs or inspection output in `output.txt`.
/// - Mutation tools (`write_to_file`, `replace_file_content`, `write_file`,
///   `edit_file`) must NEVER be enriched here because their `output.txt` only
///   contains generic confirmation strings ("Created file..."), whereas
///   `ai-memory` extracts the real code from `args.CodeContent` /
///   `args.ReplacementContent` / `args.Content` / `args.Replacement`.
///   Overwriting with `tool_response` would destroy that code capture.
/// - Unproven generic tools (`read_resource`, `call_mcp_tool`) fail closed to
///   `ToolFamily::Unknown`, and `read_url_content` is excluded from `output.txt`
///   enrichment.
#[must_use]
pub fn is_output_eligible(tool_name: &str) -> bool {
    matches!(
        tool_name.to_ascii_lowercase().as_str(),
        "run_command"
            | "view_file"
            | "read_file"
            | "list_dir"
            | "find_by_name"
            | "grep_search"
            | "search_web"
            | "manage_task"
            | "manage_subagents"
    )
}

/// Resolves an artifact directory path, expanding leading `~` or `~/`
/// if `home_dir` is provided.
#[must_use]
pub fn resolve_artifact_dir(raw_path: &str, home_dir: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(stripped) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        home_dir.map(|h| h.join(stripped))
    } else if trimmed == "~" {
        home_dir.map(Path::to_path_buf)
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// Builds the absolute path to a step's `output.txt` file given the artifact directory
/// and the step index.
#[must_use]
pub fn step_output_file_path(artifact_dir: &Path, step_idx: u64) -> PathBuf {
    artifact_dir
        .join(".system_generated")
        .join("steps")
        .join(step_idx.to_string())
        .join("output.txt")
}

/// Reads up to `max_bytes` from `output_path`, ensuring it is a regular file
/// (preventing symlink traversal and blocking on FIFOs/special devices). Slices
/// cleanly on multi-byte UTF-8 code point boundaries and trims trailing whitespace.
/// Returns `None` if the file cannot be read, is not a regular file, or contains
/// only whitespace.
#[must_use]
pub fn read_step_output(output_path: &Path, max_bytes: usize) -> Option<String> {
    let metadata = std::fs::symlink_metadata(output_path).ok()?;
    if !metadata.is_file() {
        return None;
    }

    let file = File::open(output_path).ok()?;
    let mut reader = Read::take(file, max_bytes as u64);
    let mut buffer = Vec::new();
    reader.read_to_end(&mut buffer).ok()?;
    if buffer.is_empty() {
        return None;
    }

    let text = decode_step_output(&buffer);
    let trimmed = text.trim_end();
    if trimmed.trim().is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Decode step output read under a byte cap. A code point the cap cut in
/// half at the end is dropped; any other invalid byte (a legacy code page
/// such as cp1252, or binary output) becomes U+FFFD, so the text after it is
/// kept instead of being discarded with it.
fn decode_step_output(buffer: &[u8]) -> String {
    let mut out = String::with_capacity(buffer.len());
    let mut rest = buffer;
    loop {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                out.push_str(valid);
                return out;
            }
            Err(err) => {
                let (valid, after) = rest.split_at(err.valid_up_to());
                out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                let Some(invalid_len) = err.error_len() else {
                    return out;
                };
                out.push(char::REPLACEMENT_CHARACTER);
                rest = &after[invalid_len..];
            }
        }
    }
}

fn extract_step_idx(raw: &serde_json::Value) -> Option<u64> {
    if let Some(idx) = raw.get("stepIdx").and_then(serde_json::Value::as_u64) {
        return Some(idx);
    }
    raw.get("stepIdx")
        .and_then(serde_json::Value::as_str)
        .and_then(|s| s.parse::<u64>().ok())
}

fn extract_artifact_dir_str(raw: &serde_json::Value) -> Option<&str> {
    let path = raw
        .get("artifactDirectoryPath")
        .and_then(serde_json::Value::as_str)?;
    let trimmed = path.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn artifact_dir_from_transcript(
    raw: &serde_json::Value,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    let transcript = raw
        .get("transcriptPath")
        .and_then(serde_json::Value::as_str)?;
    let resolved = resolve_artifact_dir(transcript, home_dir)?;
    let logs_dir = resolved.parent()?;
    let sys_dir = logs_dir.parent()?;
    if sys_dir.file_name()? != ".system_generated" {
        return None;
    }
    sys_dir.parent().map(Path::to_path_buf)
}

fn extract_tool_name(raw: &serde_json::Value) -> Option<&str> {
    raw.get("toolCall")
        .and_then(|tc| tc.get("name"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| raw.get("tool").and_then(serde_json::Value::as_str))
}

/// Enriches an Antigravity hook payload by reading output from the step's `output.txt`
/// if eligible and unpopulated. Returns `true` if `tool_response` was populated.
pub fn enrich_antigravity_step_output(
    raw: &mut serde_json::Value,
    event: HookEvent,
    home_dir: Option<&Path>,
) -> bool {
    if event != HookEvent::PostToolUse {
        return false;
    }
    if raw
        .get("tool_response")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return false;
    }
    let Some(tool_name) = extract_tool_name(raw) else {
        return false;
    };
    if !is_output_eligible(tool_name) {
        return false;
    }
    let Some(step_idx) = extract_step_idx(raw) else {
        return false;
    };
    let artifact_dir = extract_artifact_dir_str(raw)
        .and_then(|p| resolve_artifact_dir(p, home_dir))
        .or_else(|| artifact_dir_from_transcript(raw, home_dir));
    let Some(artifact_dir) = artifact_dir else {
        return false;
    };
    let output_file = step_output_file_path(&artifact_dir, step_idx);
    let Some(output) = read_step_output(&output_file, MAX_ANTIGRAVITY_OUTPUT_BYTES) else {
        return false;
    };
    if let Some(obj) = raw.as_object_mut() {
        obj.insert("tool_response".into(), serde_json::Value::String(output));
        true
    } else {
        false
    }
}

/// Whether an Antigravity `Stop` closes a finished turn: the model ended it
/// on its own and nothing is still running in the background
/// (`fullyIdle`). The bundled hook reference spells the normal reason
/// `NO_TOOL_CALL` and the web page `model_stop`; both are accepted, in any
/// case. A cancelled, failed or budget-limited loop is not a checkpoint: the
/// next turn or an explicit `finalize-session` covers it.
#[must_use]
pub fn stop_is_turn_checkpoint(raw: &serde_json::Value) -> bool {
    let idle = raw.get("fullyIdle").and_then(serde_json::Value::as_bool) == Some(true);
    let failed = raw
        .get("error")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|error| !error.trim().is_empty());
    idle && !failed
        && raw
            .get("terminationReason")
            .and_then(serde_json::Value::as_str)
            .is_some_and(is_normal_termination)
}

fn is_normal_termination(reason: &str) -> bool {
    let reason = reason.trim();
    let reason = strip_prefix_ignore_ascii_case(reason, "TERMINATION_REASON_").unwrap_or(reason);
    reason.eq_ignore_ascii_case("NO_TOOL_CALL") || reason.eq_ignore_ascii_case("MODEL_STOP")
}

fn strip_prefix_ignore_ascii_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// Antigravity's app data directories under `~/.gemini`, one per surface:
/// the desktop App, the CLI (`agy`) and the IDE.
pub const ANTIGRAVITY_APP_DATA_DIRS: [&str; 3] =
    ["antigravity", "antigravity-cli", "antigravity-ide"];

/// Transcript file names a `transcriptPath` may name. The docs name
/// `transcript.jsonl`; the CLI's payload points at `transcript_full.jsonl`
/// beside it (`docs/desktop/verification-2026-10.md`).
pub const ANTIGRAVITY_TRANSCRIPT_FILES: [&str; 2] = ["transcript.jsonl", "transcript_full.jsonl"];

/// Bytes of transcript one hook reads at most. Tool output makes most of the
/// file, so a turn's new prompt sits near where the previous read stopped;
/// a backlog is picked up by the following hooks.
pub const MAX_TRANSCRIPT_SCAN_BYTES: u64 = 8 * 1024 * 1024;

/// Longest transcript line that is parsed. Longer lines (large tool output)
/// are skipped without being held in memory.
pub const MAX_TRANSCRIPT_LINE_BYTES: usize = 1024 * 1024;

/// Prompts one read returns at most; the cursor stops after the last one.
pub const MAX_TRANSCRIPT_PROMPTS: usize = 64;

/// Where the transcript reader resumes for one conversation. Persisted by
/// the caller between hook processes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptCursor {
    /// File name of the transcript the offset belongs to.
    #[serde(default)]
    pub file: Option<String>,
    /// Fingerprint of the transcript's first complete line. Antigravity only
    /// appends, so a different first line means the file was rewritten (a
    /// rewind), even when it did not get shorter.
    #[serde(default)]
    pub head: Option<String>,
    /// Byte offset just past the last line consumed.
    #[serde(default)]
    pub offset: u64,
    /// Highest `step_index` of a prompt already returned in the current
    /// file. It is cleared when the file is rewritten or truncated, because a
    /// rewind can reuse step numbers for new prompts; the prompts that file
    /// still holds come back once more and the server drops them by their
    /// content-derived ingest keys.
    #[serde(default)]
    pub last_step: Option<u64>,
    /// Highest `step_index` of an assistant reply (`PLANNER_RESPONSE`) already
    /// captured in the current file. Cleared alongside `last_step` when the
    /// transcript is rewritten or truncated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply_step: Option<u64>,
    /// Byte offset where the next `include_reply` scan starts (just after the
    /// latest `USER_INPUT` or completed reply scan), so prompt-only hooks
    /// (`PreInvocation`, non-checkpoint `Stop`) advancing `offset` never skip
    /// past an uncaptured `PLANNER_RESPONSE` from the active turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_offset: Option<u64>,
    /// The previous read stopped inside a line longer than the scan budget;
    /// the next one discards the rest of it first.
    #[serde(default)]
    pub resync: bool,
    /// Prompts returned for this conversation so far.
    #[serde(default)]
    pub prompts: u64,
}

impl TranscriptCursor {
    /// Move past part of a line that cannot be parsed within one read.
    /// A prompt-only hook can advance both positions if they started together.
    /// An earlier reply position may still have a complete response to deliver.
    fn skip_line_chunk(&mut self, start: u64, end: u64, found_newline: bool) {
        if self.reply_offset.unwrap_or(0) == start {
            self.reply_offset = Some(end);
        }
        // A reply scan can reach the oversized line after a prompt-only scan.
        // Rejoin the two positions here so resync applies to the same bytes.
        // Any intervening USER_INPUT would have advanced reply_offset.
        self.offset = end;
        self.resync = !found_newline;
    }
}

/// One user prompt recovered from a transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptPrompt {
    /// The step's `step_index`, when it has one.
    pub step_index: Option<u64>,
    /// Byte offset of the step's line, the identity of a step without an index.
    pub line_offset: u64,
    /// Prompt text, outside any `<USER_REQUEST>` wrapper.
    pub text: String,
    /// The step's `created_at`, when it is an RFC 3339 timestamp.
    pub created_at: Option<String>,
}

/// One visible assistant reply (`PLANNER_RESPONSE`) recovered from a
/// transcript turn (#2581).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptReply {
    /// The step's `step_index`, when it has one.
    pub step_index: Option<u64>,
    /// Byte offset of the step's line in the scanned transcript file.
    pub line_offset: u64,
    /// Visible reply text read from `content` (never `thinking`).
    pub text: String,
}

/// The prompts one read found and the cursor to persist after delivering them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptRead {
    /// New prompts, in transcript order.
    pub prompts: Vec<TranscriptPrompt>,
    /// The cursor to store once `prompts` are delivered.
    pub cursor: TranscriptCursor,
}

/// The prompts, optional turn-final assistant reply, and cursor produced by
/// [`read_transcript_turn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTurnRead {
    /// New prompts, in transcript order.
    pub prompts: Vec<TranscriptPrompt>,
    /// Final eligible `PLANNER_RESPONSE` in the scanned turn when
    /// `include_reply` was true.
    pub reply: Option<TranscriptReply>,
    /// Remaining transcript scan budget for optional token accounting after
    /// prompt and reply recovery has finished.
    pub remaining_scan_bytes: u64,
    /// The cursor to store once `prompts` (and `reply`, if spooled) are delivered.
    pub cursor: TranscriptCursor,
}

/// The payload's `conversationId` when it is a plain id (ASCII
/// alphanumerics, `-`, `_`; Antigravity uses UUIDs). Anything else could
/// name another directory and yields `None`.
#[must_use]
pub fn antigravity_conversation_id(raw: &serde_json::Value) -> Option<&str> {
    let id = raw
        .get("conversationId")
        .and_then(serde_json::Value::as_str)?
        .trim();
    (!id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then_some(id)
}

/// Maximum number of operator-configured extra Antigravity transcript roots
/// checked per hook invocation. Keeps canonicalization work bounded.
pub const MAX_EXTRA_TRANSCRIPT_ROOTS: usize = 16;

/// The transcript a payload's `transcriptPath` names, when it is the
/// conversation's own:
/// `~/.gemini/<app>/brain/<conversationId>/.system_generated/logs/<file>`
/// with `<app>` one of [`ANTIGRAVITY_APP_DATA_DIRS`] and `<file>` one of
/// [`ANTIGRAVITY_TRANSCRIPT_FILES`]. The containment check runs on
/// canonical paths, so a symlinked `brain/<id>`, `.system_generated` or
/// `logs` directory that leads elsewhere is refused, while a symlinked
/// `~/.gemini` (dotfile managers) still works. The file itself is checked
/// when it is opened. Returns the path under the canonical directory.
#[must_use]
pub fn antigravity_transcript_path(raw: &serde_json::Value, home: &Path) -> Option<PathBuf> {
    antigravity_transcript_path_with_roots(raw, home, &[])
}

/// Like [`antigravity_transcript_path`], also accepting operator-configured
/// extra transcript roots (for example an Antigravity ACP agent whose brain
/// root lives outside `~/.gemini/<app>/brain`).
///
/// When `extra_roots` is empty, behaviour is identical to
/// [`antigravity_transcript_path`]. Each extra root is capped at
/// [`MAX_EXTRA_TRANSCRIPT_ROOTS`], must be absolute (after `~` expansion
/// against `home`), must not contain `.` or `..` components, must canonicalize
/// to a real directory, and must satisfy exact equality:
/// `canonical(logs) == canonical(extra_root)/<conversationId>/.system_generated/logs`.
#[must_use]
pub fn antigravity_transcript_path_with_roots(
    raw: &serde_json::Value,
    home: &Path,
    extra_roots: &[PathBuf],
) -> Option<PathBuf> {
    let conversation = antigravity_conversation_id(raw)?;
    let declared = raw
        .get("transcriptPath")
        .and_then(serde_json::Value::as_str)?;
    let path = resolve_artifact_dir(declared, Some(home))?;
    if !path.is_absolute() || path_has_dot_segments(&path) {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if !ANTIGRAVITY_TRANSCRIPT_FILES.contains(&name) {
        return None;
    }
    let logs = std::fs::canonicalize(path.parent()?).ok()?;
    if let Some(matched) = ANTIGRAVITY_APP_DATA_DIRS.iter().find_map(|app| {
        let brain = std::fs::canonicalize(home.join(".gemini").join(app).join("brain")).ok()?;
        let expected = brain
            .join(conversation)
            .join(".system_generated")
            .join("logs");
        (logs == expected).then(|| expected.join(name))
    }) {
        return Some(matched);
    }
    extra_roots
        .iter()
        .take(MAX_EXTRA_TRANSCRIPT_ROOTS)
        .find_map(|extra_root| {
            let canonical_root = resolve_extra_transcript_root(extra_root, home)?;
            let expected = canonical_root
                .join(conversation)
                .join(".system_generated")
                .join("logs");
            (logs == expected).then(|| expected.join(name))
        })
}

fn path_has_dot_segments(path: &Path) -> bool {
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return true;
    }
    path.to_str().is_some_and(|raw| {
        raw.split(['/', '\\'])
            .any(|segment| segment == "." || segment == "..")
    })
}

fn resolve_extra_transcript_root(root: &Path, home: &Path) -> Option<PathBuf> {
    let resolved = match root.to_str() {
        Some(raw) => resolve_artifact_dir(raw, Some(home))?,
        None => {
            if root.as_os_str().is_empty() {
                return None;
            }
            root.to_path_buf()
        }
    };
    if !resolved.is_absolute() || path_has_dot_segments(&resolved) {
        return None;
    }
    let canonical = std::fs::canonicalize(&resolved).ok()?;
    canonical.is_dir().then_some(canonical)
}

/// Open `path` only if it is a regular file, not a symlink, FIFO or device,
/// and is still the same file once open.
pub(crate) fn open_regular_file(path: &Path) -> Option<File> {
    let before = std::fs::symlink_metadata(path).ok()?;
    if !before.is_file() {
        return None;
    }
    let file = open_no_follow(path)?;
    let after = file.metadata().ok()?;
    if !after.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if before.dev() != after.dev() || before.ino() != after.ino() {
            return None;
        }
    }
    // The directories were canonical when checked, but one swapped for a
    // symlink afterwards would still be followed by the open, and the inode
    // comparison above sees the same swapped file. The descriptor's own path
    // must be the one that was checked.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd as _;
        let opened = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
        if opened != path {
            return None;
        }
    }
    Some(file)
}

/// Bytes of the first line that identify a transcript file.
const TRANSCRIPT_HEAD_BYTES: usize = 256;

/// Short fingerprint of the first complete line (or of its first
/// [`TRANSCRIPT_HEAD_BYTES`] when it is longer). `None` while the first line
/// is still being written, so a growing file is never mistaken for a
/// rewritten one. Leaves the file positioned at its start.
fn head_fingerprint(file: &mut File) -> std::io::Result<Option<String>> {
    use sha2::{Digest as _, Sha256};
    let mut buf = [0_u8; TRANSCRIPT_HEAD_BYTES];
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    file.seek(SeekFrom::Start(0))?;
    let head = match buf[..filled].iter().position(|&b| b == b'\n') {
        Some(newline) => &buf[..newline],
        None if filled == buf.len() => &buf[..],
        None => return Ok(None),
    };
    let digest = lower_hex(Sha256::digest(head));
    Ok(Some(digest[..16].to_owned()))
}

/// `O_NOFOLLOW` refuses a final-component symlink swapped in after the
/// metadata check, and `O_NONBLOCK` keeps a FIFO swapped in from blocking the
/// open (and so the hook) indefinitely; reads of a regular file are
/// unaffected.
#[cfg(unix)]
fn open_no_follow(path: &Path) -> Option<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()
}

#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> Option<File> {
    File::open(path).ok()
}

/// Read the user prompts written to `path` since `cursor`. At most
/// [`MAX_TRANSCRIPT_SCAN_BYTES`] are read and [`MAX_TRANSCRIPT_PROMPTS`]
/// returned; a line still being written is left for the next read. `None`
/// when the file is not a readable regular file.
#[must_use]
pub fn read_transcript_prompts(path: &Path, cursor: &TranscriptCursor) -> Option<TranscriptRead> {
    let turn = read_transcript_turn(path, cursor, false)?;
    Some(TranscriptRead {
        prompts: turn.prompts,
        cursor: turn.cursor,
    })
}

/// Read the user prompts and, when `include_reply` is true, the turn's final
/// completed `PLANNER_RESPONSE` reply written to `path` since `cursor` (#2581).
///
/// Only `source == "MODEL"`, `type == "PLANNER_RESPONSE"` steps whose `status`
/// is absent or `"DONE"` (case-insensitive) and whose `content` has non-empty
/// visible text are considered; `thinking` is never read. Any `USER_INPUT`
/// step clears an earlier candidate reply so an uncaptured reply from a prior
/// turn never bleeds into a later turn, and `step_index <= cursor.last_reply_step`
/// is skipped so a turn without a new reply never re-emits an earlier one.
#[must_use]
pub fn read_transcript_turn(
    path: &Path,
    cursor: &TranscriptCursor,
    include_reply: bool,
) -> Option<TranscriptTurnRead> {
    let name = path.file_name()?.to_str()?.to_owned();
    let mut file = open_regular_file(path)?;
    let len = file.metadata().ok()?.len();
    let head = head_fingerprint(&mut file).ok()?;
    let mut next = cursor.clone();
    let rewritten = matches!((&next.head, &head), (Some(old), Some(new)) if old != new);
    if next.file.as_deref() != Some(name.as_str()) || len < next.offset || rewritten {
        next.file = Some(name.clone());
        next.offset = 0;
        next.resync = false;
        next.last_step = None;
        next.last_reply_step = None;
        next.reply_offset = None;
    }
    if head.is_some() {
        next.head = head;
    }
    let prompt_floor = next.offset;
    let scan_start = if include_reply {
        next.reply_offset.unwrap_or(0).min(prompt_floor)
    } else {
        prompt_floor
    };
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    reader.seek(SeekFrom::Start(scan_start)).ok()?;
    let mut pos = scan_start;
    let mut scanned = 0_u64;
    let mut prompts = Vec::new();
    if next.resync && scan_start == prompt_floor {
        let (consumed, found) =
            skip_through_newline(&mut reader, MAX_TRANSCRIPT_SCAN_BYTES).ok()?;
        scanned += consumed;
        pos += consumed;
        next.skip_line_chunk(scan_start, pos, found);
        if !found {
            return Some(TranscriptTurnRead {
                prompts,
                reply: None,
                remaining_scan_bytes: 0,
                cursor: next,
            });
        }
    }
    let mut line = Vec::new();
    let mut candidate_reply: Option<ParsedTranscriptReply> = None;
    let mut saw_oversized_line = false;
    while prompts.len() < MAX_TRANSCRIPT_PROMPTS {
        let line_offset = pos;
        let budget = MAX_TRANSCRIPT_SCAN_BYTES.saturating_sub(scanned);
        let consumed = match read_bounded_line(&mut reader, &mut line, budget).ok()? {
            LineRead::Eof => break,
            LineRead::Complete(consumed) => consumed,
            // A final line with no newline yet: take it only once it is a
            // whole JSON object, otherwise it is still being written.
            LineRead::Unterminated(consumed) => {
                if !serde_json::from_slice::<serde_json::Value>(&line)
                    .is_ok_and(|value| value.is_object())
                {
                    scanned += consumed;
                    break;
                }
                consumed
            }
            LineRead::OutOfBudget(consumed) => {
                scanned += consumed;
                // A line longer than a whole read is skipped in pieces;
                // otherwise the next read starts on it with a full budget.
                if line_offset == scan_start {
                    pos += consumed;
                    next.skip_line_chunk(scan_start, pos, false);
                }
                break;
            }
        };
        scanned += consumed;
        pos += consumed;
        if pos > next.offset {
            next.offset = pos;
            next.resync = false;
        }
        if line.is_empty() && consumed > MAX_TRANSCRIPT_LINE_BYTES as u64 {
            saw_oversized_line = true;
            continue;
        }
        if line_is_user_input_step(&line) {
            candidate_reply = None;
            saw_oversized_line = false;
            next.reply_offset = Some(pos);
        }
        if line_offset >= prompt_floor
            && let Some(prompt) = parse_transcript_prompt(&line, line_offset)
        {
            if let (Some(step), Some(last)) = (prompt.step_index, next.last_step)
                && step <= last
            {
                continue;
            }
            if let Some(step) = prompt.step_index {
                next.last_step = Some(next.last_step.map_or(step, |last| last.max(step)));
            }
            next.prompts += 1;
            prompts.push(prompt);
            continue;
        }
        if include_reply && let Some(parsed) = parse_transcript_reply(&line, line_offset) {
            if let (Some(step), Some(last)) = (parsed.step_index, next.last_reply_step)
                && step <= last
            {
                continue;
            }
            candidate_reply = Some(parsed);
        }
    }

    let mut remaining_scan_bytes = MAX_TRANSCRIPT_SCAN_BYTES.saturating_sub(scanned);
    let reply = if include_reply {
        next.reply_offset = Some(pos);
        finalize_transcript_reply(
            path,
            &name,
            candidate_reply,
            saw_oversized_line,
            &mut remaining_scan_bytes,
            &mut next,
        )
    } else {
        None
    };

    Some(TranscriptTurnRead {
        prompts,
        reply,
        remaining_scan_bytes,
        cursor: next,
    })
}

enum LineRead {
    Eof,
    /// A newline-terminated line; bytes consumed including the newline.
    Complete(u64),
    /// End of file inside a line.
    Unterminated(u64),
    /// The budget ran out inside a line.
    OutOfBudget(u64),
}

/// Build the cumulative `_ai_memory_usage` marker from measured planner and
/// compaction steps in a conversation's validated transcript. ACP sessions can record
/// per-response counters here without invoking the terminal status line.
/// Read a bounded snapshot from the beginning. A partial scan cannot supply
/// a session total, even when the tail contains a completed response.
#[must_use]
pub fn read_transcript_usage(path: &Path, remaining_budget: u64) -> Option<serde_json::Value> {
    let mut budget = remaining_budget.min(MAX_TRANSCRIPT_SCAN_BYTES);
    let sibling = match path.file_name()?.to_str()? {
        "transcript.jsonl" => "transcript_full.jsonl",
        "transcript_full.jsonl" => "transcript.jsonl",
        _ => return None,
    };
    // Both files describe the same steps. Prefer the hook's declared file,
    // then its guarded sibling when the declared copy lacks complete counters.
    usage_from_one_transcript(path, &mut budget)
        .or_else(|| usage_from_one_transcript(&path.with_file_name(sibling), &mut budget))
}

fn parse_json_u64(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse::<u64>().ok())
}

fn optional_json_u64(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<Option<u64>> {
    match obj.get(key) {
        None | Some(serde_json::Value::Null) => Some(None),
        Some(v) => parse_json_u64(v).map(Some),
    }
}

fn parse_bounded_model(value: &serde_json::Value) -> Option<String> {
    let raw = value
        .as_str()
        .or_else(|| value.as_object()?.get("id")?.as_str())?
        .trim();
    if raw.is_empty() {
        return None;
    }
    let end = raw.floor_char_boundary(64);
    (!raw[..end].is_empty()).then(|| raw[..end].to_owned())
}

fn usage_from_one_transcript(path: &Path, budget: &mut u64) -> Option<serde_json::Value> {
    struct MeasuredStep {
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        model: Option<String>,
    }

    let file = open_regular_file(path)?;
    let len = file.metadata().ok()?.len();
    *budget = budget.checked_sub(len)?;
    let mut reader = BufReader::new(file.take(len));
    let mut line = Vec::new();
    let mut steps = std::collections::BTreeMap::new();
    let mut bytes = 0;
    while bytes < len {
        let n = match read_bounded_line(&mut reader, &mut line, len - bytes + 1).ok()? {
            LineRead::Complete(n) | LineRead::Unterminated(n) => {
                bytes += n;
                n
            }
            LineRead::Eof | LineRead::OutOfBudget(_) => return None,
        };
        // An oversized line leaves `line` empty and could hide a measured step.
        if line.is_empty() && n > MAX_TRANSCRIPT_LINE_BYTES as u64 {
            return None;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let value = serde_json::from_slice::<serde_json::Value>(&line).ok()?;
        let obj = value.as_object()?;
        let Some(status) = obj.get("status").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if !status.trim().eq_ignore_ascii_case("DONE") {
            continue;
        }
        let Some(raw_kind) = obj.get("type").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let upper_kind = raw_kind.trim().to_ascii_uppercase();
        let is_planner_kind =
            upper_kind == "PLANNER_RESPONSE" || upper_kind.ends_with("_PLANNER_RESPONSE");
        let is_checkpoint_kind = upper_kind == "CHECKPOINT" || upper_kind.ends_with("_CHECKPOINT");
        if !is_planner_kind && !is_checkpoint_kind {
            continue;
        }
        let source_upper = match obj.get("source") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(v.as_str()?.trim().to_ascii_uppercase()),
        };
        let measured_planner = is_planner_kind
            && source_upper
                .as_deref()
                .is_none_or(|source| source == "MODEL" || source.ends_with("_MODEL"));
        // A /compact summary is a billed call. Ordinary system checkpoints
        // carry no counters and contribute nothing.
        let has_any_counter = [
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
        ]
        .into_iter()
        .any(|key| obj.get(key).is_some_and(|v| !v.is_null()));
        let measured_checkpoint = is_checkpoint_kind
            && source_upper
                .as_deref()
                .is_some_and(|source| source == "SYSTEM" || source.ends_with("_SYSTEM"))
            && has_any_counter;
        if !measured_planner && !measured_checkpoint {
            continue;
        }
        let step_index = obj.get("step_index").and_then(parse_json_u64)?;
        let input_tokens = optional_json_u64(obj, "input_tokens")??;
        let output_tokens = optional_json_u64(obj, "output_tokens")??;
        let cache_read_tokens = optional_json_u64(obj, "cache_read_tokens")?.unwrap_or(0);
        let cache_write_tokens = optional_json_u64(obj, "cache_write_tokens")?.unwrap_or(0);
        let model = obj.get("model").and_then(parse_bounded_model);
        steps.insert(
            step_index,
            MeasuredStep {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                model,
            },
        );
    }
    let mut input = 0_u64;
    let mut output = 0_u64;
    let mut cached = 0_u64;
    let mut cache_write = 0_u64;
    let mut model = None;
    // The last completed revision of a step replaces its earlier snapshots.
    for step in steps.into_values() {
        input = input.checked_add(step.input_tokens)?;
        output = output.checked_add(step.output_tokens)?;
        cached = cached.checked_add(step.cache_read_tokens)?;
        cache_write = cache_write.checked_add(step.cache_write_tokens)?;
        if let Some(name) = step.model {
            model = Some(name);
        }
    }
    (input != 0 || output != 0 || cached != 0 || cache_write != 0).then(|| {
        serde_json::json!({
            "input_tokens": input,
            "output_tokens": output,
            "cache_read_tokens": cached,
            "cache_write_tokens": cache_write,
            "model": model,
        })
    })
}

/// Read one line into `out` (without its newline). A line longer than
/// [`MAX_TRANSCRIPT_LINE_BYTES`] is consumed but leaves `out` empty.
fn read_bounded_line(
    reader: &mut impl BufRead,
    out: &mut Vec<u8>,
    budget: u64,
) -> std::io::Result<LineRead> {
    out.clear();
    let mut consumed = 0_u64;
    let mut oversized = false;
    loop {
        if consumed >= budget {
            return Ok(LineRead::OutOfBudget(consumed));
        }
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if oversized {
                out.clear();
            }
            return Ok(if consumed == 0 {
                LineRead::Eof
            } else {
                LineRead::Unterminated(consumed)
            });
        }
        let room = usize::try_from(budget - consumed).unwrap_or(usize::MAX);
        let window = &buf[..buf.len().min(room)];
        let newline = window.iter().position(|&b| b == b'\n');
        let chunk = &window[..newline.unwrap_or(window.len())];
        if !oversized {
            if out.len() + chunk.len() <= MAX_TRANSCRIPT_LINE_BYTES {
                out.extend_from_slice(chunk);
            } else {
                oversized = true;
                out.clear();
            }
        }
        let used = newline.map_or(window.len(), |at| at + 1);
        reader.consume(used);
        consumed += used as u64;
        if newline.is_some() {
            return Ok(LineRead::Complete(consumed));
        }
    }
}

/// Discard up to and including the next newline; returns the bytes consumed
/// and whether the newline was reached within `budget`.
fn skip_through_newline(reader: &mut impl BufRead, budget: u64) -> std::io::Result<(u64, bool)> {
    let mut consumed = 0_u64;
    while consumed < budget {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok((consumed, false));
        }
        let room = usize::try_from(budget - consumed).unwrap_or(usize::MAX);
        let window = &buf[..buf.len().min(room)];
        let newline = window.iter().position(|&b| b == b'\n');
        let used = newline.map_or(window.len(), |at| at + 1);
        reader.consume(used);
        consumed += used as u64;
        if newline.is_some() {
            return Ok((consumed, true));
        }
    }
    Ok((consumed, false))
}

/// A transcript line's prompt: a `USER_INPUT` step typed by the user
/// (`source` absent or `USER_EXPLICIT`, so steps a hook injected are left
/// out) with non-empty text.
fn parse_transcript_prompt(line: &[u8], line_offset: u64) -> Option<TranscriptPrompt> {
    // Most lines are tool steps; only parse the ones that can be a prompt.
    if !line
        .windows(b"USER_INPUT".len())
        .any(|window| window.eq_ignore_ascii_case(b"USER_INPUT"))
    {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    let step = value.as_object()?;
    let kind = step.get("type")?.as_str()?.trim();
    if !(kind.eq_ignore_ascii_case("USER_INPUT")
        || kind.to_ascii_uppercase().ends_with("_USER_INPUT"))
    {
        return None;
    }
    if let Some(source) = step.get("source") {
        let source = source.as_str()?.trim().to_ascii_uppercase();
        if source != "USER_EXPLICIT" && !source.ends_with("_USER_EXPLICIT") {
            return None;
        }
    }
    let content = content_text(step.get("content")?)?;
    let text = user_request_text(&content).trim();
    if text.is_empty() {
        return None;
    }
    let step_index = step.get("step_index").and_then(|index| {
        index
            .as_u64()
            .or_else(|| index.as_str().and_then(|s| s.trim().parse().ok()))
    });
    let created_at = step
        .get("created_at")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|at| at.parse::<jiff::Timestamp>().is_ok())
        .map(str::to_owned);
    Some(TranscriptPrompt {
        step_index,
        line_offset,
        text: text.to_owned(),
        created_at,
    })
}

/// `content` as text: a string, or the strings and `text` fields of an
/// array or object of parts.
fn content_text(content: &serde_json::Value) -> Option<String> {
    match content {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Object(part) => part
            .get("text")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        serde_json::Value::Array(parts) => {
            let texts: Vec<&str> = parts
                .iter()
                .filter_map(|part| {
                    part.as_str()
                        .or_else(|| part.get("text").and_then(serde_json::Value::as_str))
                })
                .collect();
            (!texts.is_empty()).then(|| texts.join("\n"))
        }
        _ => None,
    }
}

/// The text inside `<USER_REQUEST>…</USER_REQUEST>` when the CLI's full
/// transcript wraps the prompt that way; the whole content otherwise.
fn user_request_text(content: &str) -> &str {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    let Some(start) = content.find(OPEN) else {
        return content;
    };
    let inner = &content[start + OPEN.len()..];
    inner.find(CLOSE).map_or(inner, |end| &inner[..end])
}

#[derive(Debug, Clone)]
struct ParsedTranscriptReply {
    step_index: Option<u64>,
    line_offset: u64,
    text: String,
    content_truncated: bool,
}

/// Whether `line` is a `USER_INPUT` step (explicit user input that starts a
/// new turn), used to clear any candidate reply from an earlier turn.
fn line_is_user_input_step(line: &[u8]) -> bool {
    if !line
        .windows(b"USER_INPUT".len())
        .any(|window| window.eq_ignore_ascii_case(b"USER_INPUT"))
    {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
        return false;
    };
    let Some(step) = value.as_object() else {
        return false;
    };
    let Some(kind) = step
        .get("type")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
    else {
        return false;
    };
    if !(kind.eq_ignore_ascii_case("USER_INPUT")
        || kind.to_ascii_uppercase().ends_with("_USER_INPUT"))
    {
        return false;
    }
    match step.get("source") {
        None => true,
        Some(source) => source.as_str().is_some_and(|raw| {
            let upper = raw.trim().to_ascii_uppercase();
            upper == "USER_EXPLICIT" || upper.ends_with("_USER_EXPLICIT")
        }),
    }
}

/// Parse an eligible `PLANNER_RESPONSE` step: `source == "MODEL"`,
/// `type == "PLANNER_RESPONSE"`, `status` absent or `"DONE"` (case-insensitive),
/// and non-empty visible `content` text. `thinking` is never read.
fn parse_transcript_reply(line: &[u8], line_offset: u64) -> Option<ParsedTranscriptReply> {
    if !line
        .windows(b"PLANNER_RESPONSE".len())
        .any(|window| window.eq_ignore_ascii_case(b"PLANNER_RESPONSE"))
    {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    let step = value.as_object()?;
    if step
        .get("source")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        != Some("MODEL")
    {
        return None;
    }
    if step
        .get("type")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        != Some("PLANNER_RESPONSE")
    {
        return None;
    }
    if let Some(status) = step.get("status") {
        let ok = status
            .as_str()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("DONE"));
        if !ok {
            return None;
        }
    }
    let content = visible_content_text(step.get("content")?)?;
    if content.trim().is_empty() {
        return None;
    }
    let step_index = step.get("step_index").and_then(|index| {
        index
            .as_u64()
            .or_else(|| index.as_str().and_then(|s| s.trim().parse().ok()))
    });
    let content_truncated = step
        .get("truncated_fields")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|fields| {
            fields.iter().any(|field| {
                field
                    .as_str()
                    .is_some_and(|name| name.trim().eq_ignore_ascii_case("content"))
            })
        });
    Some(ParsedTranscriptReply {
        step_index,
        line_offset,
        text: content,
        content_truncated,
    })
}

/// Extract visible text from `content` while ignoring reasoning/thinking or
/// unrecognized structured parts (matching `#2570`'s workstream convention).
fn visible_content_text(content: &serde_json::Value) -> Option<String> {
    let text_part = |part: &serde_json::Value| -> Option<String> {
        match part {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Object(object) => {
                if object
                    .get("type")
                    .is_some_and(|kind| !matches!(kind.as_str(), Some("text" | "output_text")))
                {
                    return None;
                }
                object
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            }
            _ => None,
        }
    };
    match content {
        serde_json::Value::Array(parts) => {
            let texts: Vec<String> = parts.iter().filter_map(text_part).collect();
            (!texts.is_empty()).then(|| texts.join("\n"))
        }
        _ => text_part(content),
    }
}

/// Scrub before head+tail capping when a reply exceeds the 64 KiB raw client
/// input ceiling, so a long reply still produces a sanitized excerpt without
/// cutting a secret in half.
fn scrub_and_cap_oversized_reply(text: &str) -> String {
    if text.len() <= ASSISTANT_MESSAGE_MAX_INPUT_BYTES {
        return text.to_owned();
    }
    let scrubbed = Sanitizer::builtin().scrub(text);
    truncate_utf8_bytes_head_tail(&scrubbed, OBSERVATION_BODY_MAX_BYTES)
}

fn finalize_transcript_reply(
    path: &Path,
    name: &str,
    candidate: Option<ParsedTranscriptReply>,
    saw_oversized_line: bool,
    remaining_budget: &mut u64,
    next: &mut TranscriptCursor,
) -> Option<TranscriptReply> {
    if let Some(mut candidate) = candidate {
        if name == "transcript.jsonl"
            && candidate.content_truncated
            && *remaining_budget > 0
            && let Some(target_step) = candidate.step_index
        {
            let full_path = path.with_file_name("transcript_full.jsonl");
            if let Some(full_text) =
                lookup_full_transcript_step(&full_path, target_step, remaining_budget)
            {
                let normalized = scrub_and_cap_oversized_reply(&full_text);
                if !normalized.trim().is_empty() {
                    candidate.text = normalized;
                }
            }
        }
        if candidate.text.len() > ASSISTANT_MESSAGE_MAX_INPUT_BYTES {
            candidate.text = scrub_and_cap_oversized_reply(&candidate.text);
        }
        if candidate.text.trim().is_empty() {
            return None;
        }
        if let Some(step) = candidate.step_index {
            next.last_reply_step = Some(next.last_reply_step.map_or(step, |last| last.max(step)));
        }
        return Some(TranscriptReply {
            step_index: candidate.step_index,
            line_offset: candidate.line_offset,
            text: candidate.text,
        });
    }

    // If `transcript_full.jsonl` had a `> MAX_TRANSCRIPT_LINE_BYTES` line in
    // the current turn, fall back to sibling `transcript.jsonl` (~4 KB per
    // truncated field) so an extra-long reply still yields a sanitized excerpt.
    if name == "transcript_full.jsonl" && saw_oversized_line && *remaining_budget > 0 {
        let compact_path = path.with_file_name("transcript.jsonl");
        if let Some(mut fallback) =
            lookup_compact_transcript_reply(&compact_path, next.last_reply_step, remaining_budget)
        {
            fallback.text = scrub_and_cap_oversized_reply(&fallback.text);
            if !fallback.text.trim().is_empty() {
                if let Some(step) = fallback.step_index {
                    next.last_reply_step =
                        Some(next.last_reply_step.map_or(step, |last| last.max(step)));
                }
                return Some(TranscriptReply {
                    step_index: fallback.step_index,
                    line_offset: fallback.line_offset,
                    text: fallback.text,
                });
            }
        }
    }

    None
}

/// Reserve the sibling's readable window from the shared turn budget. Limit
/// the reader to that snapshot even if the harness appends while we read it.
fn sibling_reply_window(path: &Path, remaining_budget: &mut u64) -> Option<(impl BufRead, u64)> {
    let mut file = open_regular_file(path)?;
    let len = file.metadata().ok()?.len();
    let budget = *remaining_budget;
    let window = len.min(budget);
    if len > budget {
        file.seek(SeekFrom::Start(len - budget)).ok()?;
    }
    *remaining_budget -= window;
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(window));
    if len > budget {
        let (consumed, found) = skip_through_newline(&mut reader, budget).ok()?;
        return found.then_some((reader, budget - consumed));
    }
    Some((reader, budget))
}

/// Look up a specific `PLANNER_RESPONSE` in sibling `transcript_full.jsonl`.
fn lookup_full_transcript_step(
    path: &Path,
    target_step: u64,
    remaining_budget: &mut u64,
) -> Option<String> {
    let (mut reader, budget) = sibling_reply_window(path, remaining_budget)?;
    let mut scanned = 0_u64;
    let mut line = Vec::new();
    let mut matched = None;
    loop {
        let remaining = budget.saturating_sub(scanned);
        let consumed = match read_bounded_line(&mut reader, &mut line, remaining).ok()? {
            LineRead::Eof | LineRead::OutOfBudget(_) => break,
            LineRead::Complete(consumed) => consumed,
            LineRead::Unterminated(consumed) => {
                if !serde_json::from_slice::<serde_json::Value>(&line)
                    .is_ok_and(|value| value.is_object())
                {
                    break;
                }
                consumed
            }
        };
        scanned += consumed;
        if let Some(parsed) = parse_transcript_reply(&line, 0)
            && parsed.step_index == Some(target_step)
        {
            matched = Some(parsed.text);
        }
    }
    matched
}

/// Read the latest turn's final `PLANNER_RESPONSE` from sibling
/// `transcript.jsonl` within `budget` bytes when `transcript_full.jsonl`
/// skipped an oversized (>1 MiB) reply line.
fn lookup_compact_transcript_reply(
    path: &Path,
    last_reply_step: Option<u64>,
    remaining_budget: &mut u64,
) -> Option<ParsedTranscriptReply> {
    let (mut reader, budget) = sibling_reply_window(path, remaining_budget)?;
    let mut scanned = 0_u64;
    let mut line = Vec::new();
    let mut candidate = None;
    loop {
        let remaining = budget.saturating_sub(scanned);
        let consumed = match read_bounded_line(&mut reader, &mut line, remaining).ok()? {
            LineRead::Eof | LineRead::OutOfBudget(_) => break,
            LineRead::Complete(consumed) => consumed,
            LineRead::Unterminated(consumed) => {
                if !serde_json::from_slice::<serde_json::Value>(&line)
                    .is_ok_and(|value| value.is_object())
                {
                    break;
                }
                consumed
            }
        };
        scanned += consumed;
        if line_is_user_input_step(&line) {
            candidate = None;
            continue;
        }
        if let Some(parsed) = parse_transcript_reply(&line, 0) {
            if let (Some(step), Some(last)) = (parsed.step_index, last_reply_step)
                && step <= last
            {
                continue;
            }
            candidate = Some(parsed);
        }
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn test_is_output_eligible() {
        // Arrange & Assert: Eligible tools (case-insensitive)
        assert!(is_output_eligible("run_command"));
        assert!(is_output_eligible("RUN_COMMAND"));
        assert!(is_output_eligible("view_file"));
        assert!(is_output_eligible("View_File"));
        assert!(is_output_eligible("read_file"));
        assert!(is_output_eligible("Read_File"));
        assert!(is_output_eligible("list_dir"));
        assert!(is_output_eligible("find_by_name"));
        assert!(is_output_eligible("grep_search"));
        assert!(is_output_eligible("search_web"));
        assert!(is_output_eligible("manage_task"));
        assert!(is_output_eligible("manage_subagents"));

        // Arrange & Assert: Ineligible tools (edit tools, UI, media, unproven)
        assert!(!is_output_eligible("write_to_file"));
        assert!(!is_output_eligible("replace_file_content"));
        assert!(!is_output_eligible("multi_replace_file_content"));
        assert!(!is_output_eligible("write_file"));
        assert!(!is_output_eligible("edit_file"));
        assert!(!is_output_eligible("generate_image"));
        assert!(!is_output_eligible("ask_question"));
        assert!(!is_output_eligible("schedule"));
        assert!(!is_output_eligible("read_url_content"));
        assert!(!is_output_eligible("read_resource"));
        assert!(!is_output_eligible("call_mcp_tool"));
        assert!(!is_output_eligible("unknown_tool"));
    }

    #[test]
    fn test_resolve_artifact_dir() {
        let fake_home = Path::new("/custom/home");

        // Act & Assert
        assert_eq!(
            resolve_artifact_dir("/abs/path", Some(fake_home)),
            Some(PathBuf::from("/abs/path"))
        );
        assert_eq!(
            resolve_artifact_dir("~/workspace/dir", Some(fake_home)),
            Some(PathBuf::from("/custom/home/workspace/dir"))
        );
        assert_eq!(
            resolve_artifact_dir("~", Some(fake_home)),
            Some(PathBuf::from("/custom/home"))
        );
        assert_eq!(resolve_artifact_dir("~/workspace/dir", None), None);
        assert_eq!(resolve_artifact_dir("", Some(fake_home)), None);
        assert_eq!(resolve_artifact_dir("   ", Some(fake_home)), None);
    }

    #[test]
    fn test_read_step_output_bounds_and_trims() {
        // Arrange
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("output.txt");
        let content = "Hello from output.txt   \n\n";
        fs::write(&file_path, content).unwrap();

        // Act
        let read = read_step_output(&file_path, 1024);

        // Assert
        assert_eq!(read, Some("Hello from output.txt".to_string()));

        // Act: max_bytes truncate
        let truncated = read_step_output(&file_path, 5);
        assert_eq!(truncated, Some("Hello".to_string()));
    }

    #[test]
    #[cfg(unix)]
    fn test_read_step_output_rejects_symlink() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let target = dir.path().join("real_output.txt");
        let link = dir.path().join("output.txt");
        fs::write(&target, "secret content").unwrap();
        symlink(&target, &link).unwrap();

        assert_eq!(read_step_output(&link, 1024), None);
    }

    #[test]
    fn test_read_step_output_handles_multibyte_utf8_truncation() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("output.txt");
        // "🦀" is 4 bytes. "abc🦀def" with limit 5 truncates inside the emoji.
        fs::write(&file_path, "abc🦀def").unwrap();

        let read = read_step_output(&file_path, 5);
        assert_eq!(read, Some("abc".to_string()));
    }

    /// Output that is not valid UTF-8 (cp1252 text from a Windows command,
    /// or binary data) must not lose everything after the first bad byte,
    /// nor all of it when the bad byte comes first.
    #[test]
    fn test_read_step_output_keeps_text_around_invalid_utf8() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("output.txt");

        fs::write(&file_path, b"ok\n\xff tail").unwrap();
        assert_eq!(
            read_step_output(&file_path, 1024),
            Some("ok\n\u{FFFD} tail".to_string())
        );

        fs::write(&file_path, b"\xe9chec: build failed").unwrap();
        assert_eq!(
            read_step_output(&file_path, 1024),
            Some("\u{FFFD}chec: build failed".to_string())
        );

        // An invalid byte and a code point cut by the cap in one read.
        let mut bytes = b"a\xffb".to_vec();
        bytes.extend_from_slice("🦀".as_bytes());
        fs::write(&file_path, &bytes).unwrap();
        assert_eq!(
            read_step_output(&file_path, 5),
            Some("a\u{FFFD}b".to_string())
        );
    }

    #[test]
    fn test_read_step_output_missing_or_empty() {
        // Arrange
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("empty.txt");
        fs::write(&file_path, "   \n\t").unwrap();

        // Act & Assert
        assert_eq!(read_step_output(&file_path, 1024), None);
        assert_eq!(
            read_step_output(&dir.path().join("nonexistent.txt"), 1024),
            None
        );
    }

    #[test]
    fn test_enrich_antigravity_step_output_success() {
        // Arrange
        let dir = tempdir().unwrap();
        let step_dir = dir.path().join(".system_generated").join("steps").join("5");
        fs::create_dir_all(&step_dir).unwrap();
        fs::write(
            step_dir.join("output.txt"),
            "npm test passed: 42 tests OK\n",
        )
        .unwrap();

        let mut payload = serde_json::json!({
            "toolCall": {
                "name": "run_command",
                "args": {
                    "CommandLine": "npm test"
                }
            },
            "stepIdx": 5,
            "artifactDirectoryPath": dir.path().to_str().unwrap()
        });

        // Act
        let enriched = enrich_antigravity_step_output(&mut payload, HookEvent::PostToolUse, None);

        // Assert
        assert!(enriched);
        assert_eq!(
            payload
                .get("tool_response")
                .and_then(serde_json::Value::as_str),
            Some("npm test passed: 42 tests OK")
        );
    }

    #[test]
    fn test_enrich_antigravity_step_output_falls_back_to_transcript_path() {
        // Arrange
        let dir = tempdir().unwrap();
        let logs_dir = dir.path().join(".system_generated").join("logs");
        let step_dir = dir
            .path()
            .join(".system_generated")
            .join("steps")
            .join("12");
        fs::create_dir_all(&logs_dir).unwrap();
        fs::create_dir_all(&step_dir).unwrap();
        let transcript = logs_dir.join("transcript.jsonl");
        fs::write(&transcript, "").unwrap();
        fs::write(step_dir.join("output.txt"), "found file content").unwrap();

        let mut payload = serde_json::json!({
            "toolCall": {
                "name": "view_file",
                "args": {"AbsolutePath": "/workspace/src/lib.rs"}
            },
            "stepIdx": "12",
            "transcriptPath": transcript.to_str().unwrap()
        });

        // Act
        let enriched = enrich_antigravity_step_output(&mut payload, HookEvent::PostToolUse, None);

        // Assert
        assert!(enriched);
        assert_eq!(
            payload
                .get("tool_response")
                .and_then(serde_json::Value::as_str),
            Some("found file content")
        );
    }

    #[test]
    fn test_enrich_antigravity_step_output_bypasses_ineligible_tools() {
        // Arrange: write_to_file must NEVER be enriched with output.txt
        let dir = tempdir().unwrap();
        let step_dir = dir.path().join(".system_generated").join("steps").join("1");
        fs::create_dir_all(&step_dir).unwrap();
        fs::write(step_dir.join("output.txt"), "Created file test.rs").unwrap();

        let mut payload = serde_json::json!({
            "toolCall": {
                "name": "write_to_file",
                "args": {
                    "TargetFile": "/workspace/test.rs",
                    "CodeContent": "fn main() {}"
                }
            },
            "stepIdx": 1,
            "artifactDirectoryPath": dir.path().to_str().unwrap()
        });

        // Act
        let enriched = enrich_antigravity_step_output(&mut payload, HookEvent::PostToolUse, None);

        // Assert
        assert!(!enriched);
        assert!(payload.get("tool_response").is_none());
    }

    #[test]
    fn test_enrich_antigravity_step_output_supports_1_5_read_file_and_skips_write_edit() {
        let dir = tempdir().unwrap();
        let step_dir = dir.path().join(".system_generated").join("steps").join("7");
        fs::create_dir_all(&step_dir).unwrap();
        fs::write(
            step_dir.join("output.txt"),
            "pub fn answer() -> u32 { 42 }\n",
        )
        .unwrap();

        let mut read_payload = serde_json::json!({
            "toolCall": {
                "name": "read_file",
                "args": {"Path": "/workspace/src/lib.rs"}
            },
            "stepIdx": 7,
            "artifactDirectoryPath": dir.path().to_str().unwrap()
        });
        assert!(enrich_antigravity_step_output(
            &mut read_payload,
            HookEvent::PostToolUse,
            None
        ));
        assert_eq!(
            read_payload
                .get("tool_response")
                .and_then(serde_json::Value::as_str),
            Some("pub fn answer() -> u32 { 42 }")
        );

        for (tool, args) in [
            (
                "write_file",
                serde_json::json!({"Path": "/workspace/new.rs", "Content": "fn main() {}"}),
            ),
            (
                "edit_file",
                serde_json::json!({"Path": "/workspace/new.rs", "Target": "a", "Replacement": "b"}),
            ),
        ] {
            let mut payload = serde_json::json!({
                "toolCall": {"name": tool, "args": args},
                "stepIdx": 7,
                "artifactDirectoryPath": dir.path().to_str().unwrap()
            });
            assert!(
                !enrich_antigravity_step_output(&mut payload, HookEvent::PostToolUse, None),
                "{tool} must not be overwritten with output.txt"
            );
            assert!(payload.get("tool_response").is_none());
        }
    }

    #[test]
    fn test_enrich_antigravity_step_output_ignores_non_post_tool_use() {
        // Arrange
        let dir = tempdir().unwrap();
        let step_dir = dir.path().join(".system_generated").join("steps").join("1");
        fs::create_dir_all(&step_dir).unwrap();
        fs::write(step_dir.join("output.txt"), "output").unwrap();

        let mut payload = serde_json::json!({
            "toolCall": {
                "name": "run_command",
                "args": {"CommandLine": "ls"}
            },
            "stepIdx": 1,
            "artifactDirectoryPath": dir.path().to_str().unwrap()
        });

        // Act: PreToolUse
        let enriched = enrich_antigravity_step_output(&mut payload, HookEvent::PreToolUse, None);

        // Assert
        assert!(!enriched);
        assert!(payload.get("tool_response").is_none());
    }

    #[test]
    fn test_enrich_antigravity_step_output_does_not_overwrite_existing_response() {
        // Arrange
        let dir = tempdir().unwrap();
        let step_dir = dir.path().join(".system_generated").join("steps").join("1");
        fs::create_dir_all(&step_dir).unwrap();
        fs::write(step_dir.join("output.txt"), "from disk").unwrap();

        let mut payload = serde_json::json!({
            "toolCall": {
                "name": "run_command",
                "args": {"CommandLine": "ls"}
            },
            "stepIdx": 1,
            "artifactDirectoryPath": dir.path().to_str().unwrap(),
            "tool_response": "already populated"
        });

        // Act
        let enriched = enrich_antigravity_step_output(&mut payload, HookEvent::PostToolUse, None);

        // Assert
        assert!(!enriched);
        assert_eq!(
            payload
                .get("tool_response")
                .and_then(serde_json::Value::as_str),
            Some("already populated")
        );
    }

    #[test]
    fn stop_checkpoint_needs_a_normal_reason_and_a_fully_idle_agent() {
        let cases = [
            // Bundled hook reference spellings.
            (
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true}),
                true,
            ),
            (
                serde_json::json!({"terminationReason": "no_tool_call", "fullyIdle": true}),
                true,
            ),
            (
                serde_json::json!({"terminationReason": "TERMINATION_REASON_NO_TOOL_CALL", "fullyIdle": true}),
                true,
            ),
            // Web page spelling.
            (
                serde_json::json!({"terminationReason": "model_stop", "fullyIdle": true}),
                true,
            ),
            (
                serde_json::json!({"terminationReason": " MODEL_STOP ", "fullyIdle": true, "error": ""}),
                true,
            ),
            // Background work still running.
            (
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": false}),
                false,
            ),
            (
                serde_json::json!({"terminationReason": "NO_TOOL_CALL"}),
                false,
            ),
            (
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": "true"}),
                false,
            ),
            // Abnormal ends.
            (
                serde_json::json!({"terminationReason": "NO_TOOL_CALL", "fullyIdle": true, "error": "boom"}),
                false,
            ),
            (serde_json::json!({"fullyIdle": true}), false),
            (
                serde_json::json!({"terminationReason": 0, "fullyIdle": true}),
                false,
            ),
        ];
        for (raw, expected) in cases {
            assert_eq!(stop_is_turn_checkpoint(&raw), expected, "{raw}");
        }
        for reason in [
            "MAX_INVOCATIONS",
            "MAX_FORCED_INVOCATIONS",
            "MAX_TOKEN_BUDGET_EXCEEDED",
            "ERROR",
            "USER_CANCELED",
            "TERMINAL_STEP_TYPE",
            "TERMINAL_CUSTOM_HOOK",
            "INJECTED_RESPONSE",
            "max_steps_exceeded",
            "error",
            "NO_TOOL_CALLS",
            "",
        ] {
            let raw = serde_json::json!({"terminationReason": reason, "fullyIdle": true});
            assert!(!stop_is_turn_checkpoint(&raw), "{reason}");
        }
    }

    #[test]
    fn conversation_id_must_be_a_plain_path_segment() {
        let id = |value: serde_json::Value| {
            antigravity_conversation_id(&serde_json::json!({ "conversationId": value }))
                .map(str::to_owned)
        };
        assert_eq!(
            id("ec33ebf9-0cba-4100-8142-c61503f6c587".into()).as_deref(),
            Some("ec33ebf9-0cba-4100-8142-c61503f6c587")
        );
        assert_eq!(id(" conv_1 ".into()).as_deref(), Some("conv_1"));
        for bad in ["", "  ", "..", ".", "a/b", "a\\b", "../x", "c:x", "a b"] {
            assert_eq!(id(bad.into()), None, "{bad:?}");
        }
        assert_eq!(id("a".repeat(129).into()), None);
        assert_eq!(id(serde_json::json!(7)), None);
    }

    /// `<home>/.gemini/<app>/brain/<conversation>/.system_generated/logs/<file>`
    /// with `lines` written to it.
    fn write_transcript(
        home: &Path,
        app: &str,
        conversation: &str,
        file: &str,
        lines: &[&str],
    ) -> PathBuf {
        let logs = home
            .join(".gemini")
            .join(app)
            .join("brain")
            .join(conversation)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&logs).unwrap();
        let path = logs.join(file);
        let mut text = lines.join("\n");
        if !lines.is_empty() {
            text.push('\n');
        }
        fs::write(&path, text).unwrap();
        path
    }

    fn payload_for(path: &Path, conversation: &str) -> serde_json::Value {
        serde_json::json!({
            "conversationId": conversation,
            "transcriptPath": path.to_str().unwrap(),
        })
    }

    fn canonical(path: &Path) -> PathBuf {
        fs::canonicalize(path.parent().unwrap())
            .unwrap()
            .join(path.file_name().unwrap())
    }

    #[test]
    fn transcript_path_accepts_each_surface_and_both_file_names() {
        let home = tempdir().unwrap();
        for app in ANTIGRAVITY_APP_DATA_DIRS {
            for file in ANTIGRAVITY_TRANSCRIPT_FILES {
                let path = write_transcript(home.path(), app, "conv-1", file, &[]);
                assert_eq!(
                    antigravity_transcript_path(&payload_for(&path, "conv-1"), home.path()),
                    Some(canonical(&path)),
                    "{app}/{file}"
                );
            }
        }
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-2",
            "transcript.jsonl",
            &[],
        );
        let tilde = serde_json::json!({
            "conversationId": "conv-2",
            "transcriptPath": "~/.gemini/antigravity/brain/conv-2/.system_generated/logs/transcript.jsonl",
        });
        assert_eq!(
            antigravity_transcript_path(&tilde, home.path()),
            Some(canonical(&path))
        );
    }

    /// Adversarial: `transcriptPath` is payload input. Anything but the
    /// named conversation's own transcript under the home's Antigravity
    /// data directories is refused, so a forged payload cannot make the hook
    /// read and upload another file.
    #[test]
    fn transcript_path_refuses_anything_outside_the_conversations_own_logs() {
        let home = tempdir().unwrap();
        let elsewhere = tempdir().unwrap();
        let own = write_transcript(
            home.path(),
            "antigravity",
            "conv-a",
            "transcript.jsonl",
            &[],
        );
        let other = write_transcript(
            home.path(),
            "antigravity",
            "conv-b",
            "transcript.jsonl",
            &[],
        );
        // Same layout, but not under this home.
        let foreign = write_transcript(
            elsewhere.path(),
            "antigravity",
            "conv-a",
            "transcript.jsonl",
            &[],
        );
        // Same directory, other files.
        let logs = own.parent().unwrap();
        fs::write(logs.join("secrets.jsonl"), "{}\n").unwrap();
        // Another app data directory name.
        let unknown_app = write_transcript(
            home.path(),
            "antigravity-evil",
            "conv-a",
            "transcript.jsonl",
            &[],
        );

        let refused = [
            payload_for(&other, "conv-a"),
            payload_for(&foreign, "conv-a"),
            payload_for(&logs.join("secrets.jsonl"), "conv-a"),
            payload_for(&unknown_app, "conv-a"),
            payload_for(&logs.join("../logs/transcript.jsonl"), "conv-a"),
            payload_for(&own, "../conv-a"),
            payload_for(&own, ""),
            serde_json::json!({
                "conversationId": "conv-a",
                "transcriptPath": ".gemini/antigravity/brain/conv-a/.system_generated/logs/transcript.jsonl",
            }),
            serde_json::json!({ "conversationId": "conv-a" }),
            serde_json::json!({ "conversationId": "conv-a", "transcriptPath": 5 }),
        ];
        for raw in refused {
            assert_eq!(
                antigravity_transcript_path(&raw, home.path()),
                None,
                "{raw}"
            );
        }
        // Control: the conversation's own transcript is accepted.
        assert_eq!(
            antigravity_transcript_path(&payload_for(&own, "conv-a"), home.path()),
            Some(canonical(&own))
        );
    }

    #[test]
    #[cfg(unix)]
    fn transcript_path_refuses_symlinked_directories_that_leave_the_conversation() {
        use std::os::unix::fs::symlink;
        let home = tempdir().unwrap();
        let outside = tempdir().unwrap();
        fs::create_dir_all(outside.path().join("logs")).unwrap();
        fs::write(outside.path().join("logs/transcript.jsonl"), "{}\n").unwrap();

        // `.system_generated` leads out of the conversation directory.
        let conv = home.path().join(".gemini/antigravity/brain/conv-a");
        fs::create_dir_all(&conv).unwrap();
        symlink(outside.path(), conv.join(".system_generated")).unwrap();
        let path = conv.join(".system_generated/logs/transcript.jsonl");
        assert_eq!(
            antigravity_transcript_path(&payload_for(&path, "conv-a"), home.path()),
            None
        );

        // `brain/<id>` itself leads elsewhere.
        let brain = home.path().join(".gemini/antigravity-cli/brain");
        fs::create_dir_all(&brain).unwrap();
        let target = outside.path().join("conv-b");
        fs::create_dir_all(target.join(".system_generated/logs")).unwrap();
        fs::write(
            target.join(".system_generated/logs/transcript.jsonl"),
            "{}\n",
        )
        .unwrap();
        symlink(&target, brain.join("conv-b")).unwrap();
        let path = brain.join("conv-b/.system_generated/logs/transcript.jsonl");
        assert_eq!(
            antigravity_transcript_path(&payload_for(&path, "conv-b"), home.path()),
            None
        );

        // Control: a symlinked `~/.gemini` (a dotfile manager) still works.
        let dotfiles = tempdir().unwrap();
        let real_home = tempdir().unwrap();
        let gemini = dotfiles.path().join("gemini");
        let logs = gemini.join("antigravity/brain/conv-c/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("transcript.jsonl"), "").unwrap();
        symlink(&gemini, real_home.path().join(".gemini")).unwrap();
        let declared = real_home
            .path()
            .join(".gemini/antigravity/brain/conv-c/.system_generated/logs/transcript.jsonl");
        assert_eq!(
            antigravity_transcript_path(&payload_for(&declared, "conv-c"), real_home.path()),
            Some(fs::canonicalize(&logs).unwrap().join("transcript.jsonl"))
        );
    }

    fn user_input(step: u64, content: &str) -> String {
        serde_json::json!({
            "step_index": step,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-10-18T10:00:00Z",
            "content": content,
        })
        .to_string()
    }

    fn texts(read: &TranscriptRead) -> Vec<&str> {
        read.prompts.iter().map(|p| p.text.as_str()).collect()
    }

    /// A rewind truncates or rewrites the transcript and can reuse step
    /// numbers for new prompts: they must still be returned, whether the file
    /// got shorter or kept its length. An append is not a rewrite.
    #[test]
    fn transcript_rewrites_return_new_prompts_that_reuse_step_numbers() {
        let home = tempdir().unwrap();
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-rewind",
            "transcript.jsonl",
            &[
                &user_input(0, "first long prompt about the parser module"),
                &user_input(1, "second prompt"),
            ],
        );
        let first = read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap();
        assert_eq!(
            texts(&first),
            ["first long prompt about the parser module", "second prompt"]
        );

        // Control: an append returns only the new prompt.
        let mut appended = fs::read_to_string(&path).unwrap();
        appended.push_str(&format!("{}\n", user_input(2, "third prompt")));
        fs::write(&path, &appended).unwrap();
        let after_append = read_transcript_prompts(&path, &first.cursor).unwrap();
        assert_eq!(texts(&after_append), ["third prompt"]);

        // Shorter rewrite reusing step 0.
        fs::write(&path, format!("{}\n", user_input(0, "edited"))).unwrap();
        let shorter = read_transcript_prompts(&path, &after_append.cursor).unwrap();
        assert_eq!(texts(&shorter), ["edited"]);

        // Same-or-longer rewrite reusing steps 0 and 1.
        fs::write(
            &path,
            format!(
                "{}\n{}\n",
                user_input(0, "rewritten first prompt, now even longer than before"),
                user_input(1, "rewritten second prompt that keeps growing")
            ),
        )
        .unwrap();
        let longer = read_transcript_prompts(&path, &shorter.cursor).unwrap();
        assert_eq!(
            texts(&longer),
            [
                "rewritten first prompt, now even longer than before",
                "rewritten second prompt that keeps growing"
            ]
        );
    }

    #[test]
    fn reads_prompts_from_the_app_transcript_and_the_cli_full_transcript() {
        let home = tempdir().unwrap();
        let tool = serde_json::json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "RUN_COMMAND",
            "content": "the word USER_INPUT inside tool output",
            "tool_calls": [{"name": "run_command"}],
        })
        .to_string();
        let app = write_transcript(
            home.path(),
            "antigravity",
            "conv-1",
            "transcript.jsonl",
            &[
                &user_input(0, "Fix the login bug"),
                &tool,
                &user_input(3, "Now add a test"),
            ],
        );
        let read = read_transcript_prompts(&app, &TranscriptCursor::default()).unwrap();
        assert_eq!(texts(&read), ["Fix the login bug", "Now add a test"]);
        assert_eq!(read.prompts[0].step_index, Some(0));
        assert_eq!(
            read.prompts[0].created_at.as_deref(),
            Some("2026-10-18T10:00:00Z")
        );
        assert_eq!(read.cursor.last_step, Some(3));
        assert_eq!(read.cursor.prompts, 2);
        assert_eq!(read.cursor.offset, fs::metadata(&app).unwrap().len());

        let wrapped = "<ADDITIONAL_METADATA>\nlocal time 10:00\n</ADDITIONAL_METADATA>\n\
                       <USER_REQUEST>\nRename the module\n</USER_REQUEST>";
        let cli = write_transcript(
            home.path(),
            "antigravity-cli",
            "conv-2",
            "transcript_full.jsonl",
            &[&user_input(0, wrapped)],
        );
        let read = read_transcript_prompts(&cli, &TranscriptCursor::default()).unwrap();
        assert_eq!(texts(&read), ["Rename the module"]);
    }

    #[test]
    fn skips_injected_malformed_empty_and_non_prompt_steps() {
        let home = tempdir().unwrap();
        let injected = serde_json::json!({
            "step_index": 1, "source": "HOOK", "type": "USER_INPUT", "content": "injected by a hook",
        })
        .to_string();
        let no_source = serde_json::json!({
            "step_index": 2, "type": "CORTEX_STEP_TYPE_USER_INPUT", "content": [{"text": "part one"}, "part two"],
        })
        .to_string();
        let string_index = serde_json::json!({
            "step_index": "7", "source": "USER_EXPLICIT", "type": "user_input",
            "created_at": "yesterday", "content": {"text": "object content"},
        })
        .to_string();
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-1",
            "transcript.jsonl",
            &[
                "{not json USER_INPUT",
                "",
                &injected,
                &user_input(3, "   "),
                &user_input(4, "<USER_REQUEST>  </USER_REQUEST>"),
                r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","content":5}"#,
                r#"["USER_INPUT"]"#,
                &no_source,
                &string_index,
            ],
        );
        let read = read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap();
        assert_eq!(texts(&read), ["part one\npart two", "object content"]);
        assert_eq!(read.prompts[1].step_index, Some(7));
        assert_eq!(read.prompts[1].created_at, None);
    }

    #[test]
    fn cursor_resumes_waits_for_partial_lines_and_survives_rewrites() {
        let home = tempdir().unwrap();
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-1",
            "transcript.jsonl",
            &[&user_input(0, "first")],
        );
        let first = read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap();
        assert_eq!(texts(&first), ["first"]);
        let again = read_transcript_prompts(&path, &first.cursor).unwrap();
        assert!(again.prompts.is_empty(), "nothing new since the last read");

        // A line still being written is left for the next read.
        let second = user_input(1, "second");
        let (head, tail) = second.split_at(second.len() / 2);
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, head.as_bytes()).unwrap();
        let partial = read_transcript_prompts(&path, &first.cursor).unwrap();
        assert!(partial.prompts.is_empty());
        assert_eq!(partial.cursor.offset, first.cursor.offset);
        std::io::Write::write_all(&mut file, tail.as_bytes()).unwrap();
        // Whole but not yet newline-terminated: taken once.
        let whole = read_transcript_prompts(&path, &partial.cursor).unwrap();
        assert_eq!(texts(&whole), ["second"]);
        std::io::Write::write_all(&mut file, b"\n").unwrap();
        std::io::Write::write_all(&mut file, user_input(2, "third").as_bytes()).unwrap();
        std::io::Write::write_all(&mut file, b"\n").unwrap();
        let next = read_transcript_prompts(&path, &whole.cursor).unwrap();
        assert_eq!(texts(&next), ["third"]);
        assert_eq!(next.cursor.prompts, 3);

        // Rewritten shorter: re-read from the start. A rewind can reuse step
        // numbers, so the file's prompts all come back; the ones already
        // delivered carry the same content-derived ingest key and the server
        // drops them.
        fs::write(
            &path,
            format!(
                "{}\n{}\n",
                user_input(2, "third"),
                user_input(5, "after rewrite")
            ),
        )
        .unwrap();
        let rewritten = read_transcript_prompts(&path, &next.cursor).unwrap();
        assert_eq!(texts(&rewritten), ["third", "after rewrite"]);

        // A cursor for the other transcript file starts over too.
        let mut other = rewritten.cursor.clone();
        other.file = Some("transcript_full.jsonl".into());
        other.last_step = None;
        let restarted = read_transcript_prompts(&path, &other).unwrap();
        assert_eq!(texts(&restarted), ["third", "after rewrite"]);
    }

    #[test]
    fn oversized_lines_are_skipped_without_losing_later_prompts() {
        let home = tempdir().unwrap();
        let huge = format!(
            r#"{{"step_index":1,"type":"USER_INPUT","source":"USER_EXPLICIT","content":"{}"}}"#,
            "x".repeat(MAX_TRANSCRIPT_LINE_BYTES)
        );
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-1",
            "transcript.jsonl",
            &[&user_input(0, "before"), &huge, &user_input(2, "after")],
        );
        let read = read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap();
        assert_eq!(texts(&read), ["before", "after"]);
    }

    #[test]
    fn a_line_longer_than_the_scan_budget_is_skipped_across_reads() {
        let home = tempdir().unwrap();
        let budget = usize::try_from(MAX_TRANSCRIPT_SCAN_BYTES).unwrap();
        let giant = format!(
            r#"{{"type":"TOOL","content":"{}"}}"#,
            "y".repeat(budget + 1024)
        );
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-1",
            "transcript.jsonl",
            &[&giant, &user_input(1, "after the giant line")],
        );
        let first = read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap();
        assert!(first.prompts.is_empty());
        assert!(first.cursor.resync, "stopped inside the giant line");
        assert_eq!(first.cursor.offset, MAX_TRANSCRIPT_SCAN_BYTES);
        let second = read_transcript_prompts(&path, &first.cursor).unwrap();
        assert_eq!(texts(&second), ["after the giant line"]);
        assert!(!second.cursor.resync);
    }

    #[test]
    fn checkpoint_resumes_after_a_prompt_only_hook_skips_an_oversized_tool_step() {
        let home = tempdir().unwrap();
        let budget = usize::try_from(MAX_TRANSCRIPT_SCAN_BYTES).unwrap();
        let giant = format!(
            r#"{{"type":"TOOL","content":"{}"}}"#,
            "x".repeat(budget + 1024)
        );
        let reply = r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Finished"}"#;
        let path = write_transcript(
            home.path(),
            "antigravity-cli",
            "conv-1",
            "transcript_full.jsonl",
            &[&user_input(0, "check output"), &giant, reply],
        );

        let start = read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap();
        assert_eq!(texts(&start), ["check output"]);
        let prompt_only = read_transcript_prompts(&path, &start.cursor).unwrap();
        assert!(prompt_only.prompts.is_empty());
        assert!(prompt_only.cursor.resync);
        assert_eq!(
            prompt_only.cursor.offset,
            start.cursor.offset + MAX_TRANSCRIPT_SCAN_BYTES
        );

        let stop = read_transcript_turn(&path, &prompt_only.cursor, true).unwrap();
        assert_eq!(stop.reply.unwrap().text, "Finished");
        assert!(stop.prompts.is_empty());
        assert!(!stop.cursor.resync);
        assert_eq!(stop.cursor.offset, fs::metadata(&path).unwrap().len());
        let again = read_transcript_turn(&path, &stop.cursor, true).unwrap();
        assert!(again.reply.is_none());
        assert!(again.prompts.is_empty());

        // Before both positions moved together, a persisted reply scan could
        // still be at the start of the oversized line. It must catch up too.
        let mut behind = prompt_only.cursor;
        behind.reply_offset = start.cursor.reply_offset;
        let caught_up = read_transcript_turn(&path, &behind, true).unwrap();
        assert!(caught_up.reply.is_none());
        assert_eq!(caught_up.remaining_scan_bytes, 0);
        assert_eq!(caught_up.cursor.reply_offset, Some(behind.offset));
        let stop = read_transcript_turn(&path, &caught_up.cursor, true).unwrap();
        assert_eq!(stop.reply.unwrap().step_index, Some(2));
        assert!(stop.prompts.is_empty());
    }

    /// A cursor an older version saved can have the prompt position past the
    /// oversized line while the reply position still sits at its start. The
    /// reply scan pulls the prompt position back into the line; that must
    /// neither repeat a prompt nor lose the reply after it.
    #[test]
    fn a_reply_scan_behind_a_finished_prompt_skip_repeats_no_prompt() {
        let home = tempdir().unwrap();
        let budget = usize::try_from(MAX_TRANSCRIPT_SCAN_BYTES).unwrap();
        let giant = format!(
            r#"{{"type":"TOOL","content":"{}"}}"#,
            "x".repeat(budget + 1024)
        );
        let tool = r#"{"type":"TOOL","content":"small"}"#;
        let reply = r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Finished"}"#;
        let path = write_transcript(
            home.path(),
            "antigravity-cli",
            "conv-1",
            "transcript_full.jsonl",
            &[&user_input(0, "check output"), &giant, tool, reply],
        );
        let len = fs::metadata(&path).unwrap().len();

        let start = read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap();
        assert_eq!(texts(&start), ["check output"]);
        let first = read_transcript_prompts(&path, &start.cursor).unwrap();
        let second = read_transcript_prompts(&path, &first.cursor).unwrap();
        assert!(first.prompts.is_empty() && second.prompts.is_empty());
        assert_eq!(second.cursor.offset, len);
        // An older version moved only the prompt position past the line.
        let mut behind = second.cursor;
        behind.reply_offset = start.cursor.reply_offset;

        let stop = read_transcript_turn(&path, &behind, true).unwrap();
        assert!(stop.reply.is_none());
        assert!(stop.prompts.is_empty());
        let stop = read_transcript_turn(&path, &stop.cursor, true).unwrap();
        assert_eq!(stop.reply.unwrap().text, "Finished");
        assert!(stop.prompts.is_empty());
        assert_eq!(stop.cursor.offset, len);
        let after = read_transcript_prompts(&path, &stop.cursor).unwrap();
        assert!(after.prompts.is_empty());
        let again = read_transcript_turn(&path, &stop.cursor, true).unwrap();
        assert!(again.reply.is_none());
    }

    #[test]
    fn one_read_returns_a_bounded_number_of_prompts() {
        let home = tempdir().unwrap();
        let lines: Vec<String> = (0..MAX_TRANSCRIPT_PROMPTS as u64 + 6)
            .map(|step| user_input(step, &format!("prompt {step}")))
            .collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-1",
            "transcript.jsonl",
            &refs,
        );
        let first = read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap();
        assert_eq!(first.prompts.len(), MAX_TRANSCRIPT_PROMPTS);
        let second = read_transcript_prompts(&path, &first.cursor).unwrap();
        assert_eq!(second.prompts.len(), 6);
        assert_eq!(
            second.prompts[0].text,
            format!("prompt {MAX_TRANSCRIPT_PROMPTS}")
        );
    }

    #[test]
    #[cfg(unix)]
    fn transcript_reader_refuses_symlinks_and_special_files() {
        use std::os::unix::fs::symlink;
        let home = tempdir().unwrap();
        let secret = home.path().join("secret.jsonl");
        fs::write(&secret, format!("{}\n", user_input(0, "not a transcript"))).unwrap();
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-1",
            "transcript.jsonl",
            &[],
        );
        fs::remove_file(&path).unwrap();
        symlink(&secret, &path).unwrap();
        assert_eq!(
            read_transcript_prompts(&path, &TranscriptCursor::default()),
            None
        );
        assert_eq!(
            read_transcript_prompts(path.parent().unwrap(), &TranscriptCursor::default()),
            None
        );
        // Control: the same content as a regular file is read.
        fs::remove_file(&path).unwrap();
        fs::copy(&secret, &path).unwrap();
        assert_eq!(
            texts(&read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap()),
            ["not a transcript"]
        );
    }

    /// A FIFO named like the transcript must be refused without blocking the
    /// hook, and a directory swapped for a symlink after the containment check
    /// must not let the open reach a file outside the checked path.
    #[test]
    #[cfg(target_os = "linux")]
    fn transcript_reader_refuses_fifos_and_swapped_directories() {
        use std::os::unix::fs::symlink;
        let home = tempdir().unwrap();
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-fifo",
            "transcript.jsonl",
            &[],
        );
        fs::remove_file(&path).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let started = std::time::Instant::now();
        assert_eq!(
            read_transcript_prompts(&path, &TranscriptCursor::default()),
            None
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));

        // `.system_generated` swapped for a symlink to a foreign tree.
        let path = write_transcript(
            home.path(),
            "antigravity",
            "conv-swap",
            "transcript.jsonl",
            &[&user_input(0, "real prompt")],
        );
        let system_generated = path.parent().unwrap().parent().unwrap().to_path_buf();
        let foreign = home.path().join("foreign");
        fs::create_dir_all(foreign.join("logs")).unwrap();
        fs::write(
            foreign.join("logs").join("transcript.jsonl"),
            format!("{}\n", user_input(0, "foreign secret")),
        )
        .unwrap();
        // Control: before the swap the checked path is read.
        assert_eq!(
            texts(&read_transcript_prompts(&path, &TranscriptCursor::default()).unwrap()),
            ["real prompt"]
        );
        fs::remove_dir_all(&system_generated).unwrap();
        symlink(&foreign, &system_generated).unwrap();
        assert_eq!(
            read_transcript_prompts(&path, &TranscriptCursor::default()),
            None
        );
    }

    fn write_extra_root_transcript(
        extra_root: &Path,
        conversation: &str,
        file: &str,
        lines: &[&str],
    ) -> PathBuf {
        let logs = extra_root
            .join(conversation)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&logs).unwrap();
        let path = logs.join(file);
        let mut text = lines.join("\n");
        if !lines.is_empty() {
            text.push('\n');
        }
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn extra_transcript_roots_accept_configured_acp_roots_and_enforce_bounds() {
        let home = tempdir().unwrap();
        let acp_root = tempdir().unwrap();
        let other_root = tempdir().unwrap();

        for file in ANTIGRAVITY_TRANSCRIPT_FILES {
            let path = write_extra_root_transcript(acp_root.path(), "conv-acp", file, &[]);
            // Refused by default when no extra roots are configured.
            assert_eq!(
                antigravity_transcript_path(&payload_for(&path, "conv-acp"), home.path()),
                None,
                "{file} must be refused when extra_roots is empty"
            );
            assert_eq!(
                antigravity_transcript_path_with_roots(
                    &payload_for(&path, "conv-acp"),
                    home.path(),
                    &[],
                ),
                None,
                "{file} must be refused when extra_roots is empty"
            );
            // Accepted when the ACP root is configured.
            assert_eq!(
                antigravity_transcript_path_with_roots(
                    &payload_for(&path, "conv-acp"),
                    home.path(),
                    &[acp_root.path().to_path_buf()],
                ),
                Some(canonical(&path)),
                "{file} must be accepted when configured"
            );
        }

        // Tilde-expanded extra root under home is accepted.
        let home_acp = home.path().join("acp-brain");
        let tilde_path =
            write_extra_root_transcript(&home_acp, "conv-tilde", "transcript.jsonl", &[]);
        assert_eq!(
            antigravity_transcript_path_with_roots(
                &payload_for(&tilde_path, "conv-tilde"),
                home.path(),
                &[PathBuf::from("~/acp-brain")],
            ),
            Some(canonical(&tilde_path))
        );

        // Adversarial: mismatched conversationId, non-allowlisted filename, `..`
        // traversal in declared path, `..`/`.`/relative/file extra_root, and
        // roots past MAX_EXTRA_TRANSCRIPT_ROOTS are all refused.
        let valid =
            write_extra_root_transcript(acp_root.path(), "conv-acp", "transcript.jsonl", &[]);
        let logs = valid.parent().unwrap();
        let secret = logs.join("secrets.jsonl");
        fs::write(&secret, "{}\n").unwrap();
        let file_as_root = other_root.path().join("not-a-dir");
        fs::write(&file_as_root, "x").unwrap();

        let roots = [acp_root.path().to_path_buf()];
        for raw in [
            payload_for(&valid, "other-conv"),
            payload_for(&secret, "conv-acp"),
            payload_for(&logs.join("../logs/transcript.jsonl"), "conv-acp"),
            payload_for(&logs.join("./transcript.jsonl"), "conv-acp"),
        ] {
            assert_eq!(
                antigravity_transcript_path_with_roots(&raw, home.path(), &roots),
                None,
                "must refuse {raw}"
            );
        }

        let bad_roots = [
            acp_root.path().join("sub/.."),
            acp_root.path().join("."),
            PathBuf::from("relative/acp-root"),
            PathBuf::from(""),
            file_as_root,
        ];
        assert_eq!(
            antigravity_transcript_path_with_roots(
                &payload_for(&valid, "conv-acp"),
                home.path(),
                &bad_roots,
            ),
            None,
            "malformed extra roots must be refused"
        );

        // Cap at MAX_EXTRA_TRANSCRIPT_ROOTS: an entry past the cap is ignored.
        let mut over_cap = vec![other_root.path().to_path_buf(); MAX_EXTRA_TRANSCRIPT_ROOTS];
        over_cap.push(acp_root.path().to_path_buf());
        assert_eq!(
            antigravity_transcript_path_with_roots(
                &payload_for(&valid, "conv-acp"),
                home.path(),
                &over_cap,
            ),
            None,
            "root beyond MAX_EXTRA_TRANSCRIPT_ROOTS must not be checked"
        );
    }

    #[test]
    #[cfg(unix)]
    fn extra_transcript_roots_refuse_symlink_escapes_and_non_regular_files() {
        use std::os::unix::fs::symlink;
        let home = tempdir().unwrap();
        let acp_root = tempdir().unwrap();
        let outside = tempdir().unwrap();

        // Target outside the extra root.
        let escaped_logs = outside.path().join("escaped/.system_generated/logs");
        fs::create_dir_all(&escaped_logs).unwrap();
        let escaped_file = escaped_logs.join("transcript.jsonl");
        fs::write(
            &escaped_file,
            format!("{}\n", user_input(0, "escaped prompt")),
        )
        .unwrap();

        // 1. Symlinked `<extra_root>/<id>` escaping `<extra_root>`.
        symlink(
            outside.path().join("escaped"),
            acp_root.path().join("conv-id-link"),
        )
        .unwrap();
        let id_link_path = acp_root
            .path()
            .join("conv-id-link/.system_generated/logs/transcript.jsonl");
        assert_eq!(
            antigravity_transcript_path_with_roots(
                &payload_for(&id_link_path, "conv-id-link"),
                home.path(),
                &[acp_root.path().to_path_buf()],
            ),
            None
        );

        // 2. Symlinked `.system_generated` escaping `<extra_root>`.
        let conv_sys = acp_root.path().join("conv-sys-link");
        fs::create_dir_all(&conv_sys).unwrap();
        symlink(
            outside.path().join("escaped/.system_generated"),
            conv_sys.join(".system_generated"),
        )
        .unwrap();
        let sys_link_path = conv_sys.join(".system_generated/logs/transcript.jsonl");
        assert_eq!(
            antigravity_transcript_path_with_roots(
                &payload_for(&sys_link_path, "conv-sys-link"),
                home.path(),
                &[acp_root.path().to_path_buf()],
            ),
            None
        );

        // 3. Symlinked `logs` escaping `<extra_root>`.
        let conv_logs_parent = acp_root.path().join("conv-logs-link/.system_generated");
        fs::create_dir_all(&conv_logs_parent).unwrap();
        symlink(&escaped_logs, conv_logs_parent.join("logs")).unwrap();
        let logs_link_path = conv_logs_parent.join("logs/transcript.jsonl");
        assert_eq!(
            antigravity_transcript_path_with_roots(
                &payload_for(&logs_link_path, "conv-logs-link"),
                home.path(),
                &[acp_root.path().to_path_buf()],
            ),
            None
        );

        // 4. Symlinked `transcript.jsonl` escaping `<extra_root>` is refused on open.
        let conv_file_logs = acp_root
            .path()
            .join("conv-file-link/.system_generated/logs");
        fs::create_dir_all(&conv_file_logs).unwrap();
        let file_link = conv_file_logs.join("transcript.jsonl");
        symlink(&escaped_file, &file_link).unwrap();
        let resolved = antigravity_transcript_path_with_roots(
            &payload_for(&file_link, "conv-file-link"),
            home.path(),
            &[acp_root.path().to_path_buf()],
        )
        .expect("directory containment holds; file check runs on open");
        assert_eq!(
            read_transcript_prompts(&resolved, &TranscriptCursor::default()),
            None
        );

        // 5. Non-regular file (directory named `transcript.jsonl`) is refused on open.
        let conv_dir_logs = acp_root.path().join("conv-dir-file/.system_generated/logs");
        fs::create_dir_all(conv_dir_logs.join("transcript.jsonl")).unwrap();
        let dir_as_file = conv_dir_logs.join("transcript.jsonl");
        let resolved_dir = antigravity_transcript_path_with_roots(
            &payload_for(&dir_as_file, "conv-dir-file"),
            home.path(),
            &[acp_root.path().to_path_buf()],
        )
        .unwrap();
        assert_eq!(
            read_transcript_prompts(&resolved_dir, &TranscriptCursor::default()),
            None
        );

        // Control: symlinked parent directory ABOVE `<extra_root>` is accepted.
        let real_parent = tempdir().unwrap();
        let real_root = real_parent.path().join("real-acp-root");
        let real_transcript = write_extra_root_transcript(
            &real_root,
            "conv-control",
            "transcript.jsonl",
            &[&user_input(0, "acp prompt")],
        );
        let link_parent = tempdir().unwrap();
        let linked_parent = link_parent.path().join("linked-parent");
        symlink(real_parent.path(), &linked_parent).unwrap();
        let linked_root = linked_parent.join("real-acp-root");
        let declared_via_link =
            linked_root.join("conv-control/.system_generated/logs/transcript.jsonl");
        let resolved_control = antigravity_transcript_path_with_roots(
            &payload_for(&declared_via_link, "conv-control"),
            home.path(),
            &[linked_root],
        )
        .expect("symlinked parent above extra_root must be accepted");
        assert_eq!(resolved_control, canonical(&real_transcript));
        assert_eq!(
            texts(
                &read_transcript_prompts(&resolved_control, &TranscriptCursor::default()).unwrap()
            ),
            ["acp prompt"]
        );
    }

    #[test]
    fn sibling_reply_lookup_leaves_room_for_measured_usage() {
        let temp = tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let compact = dir.join("transcript.jsonl");
        let full = dir.join("transcript_full.jsonl");
        let mut step = serde_json::json!({
            "step_index": 1, "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE",
            "content": "excerpt", "truncated_fields": ["content"],
            "input_tokens": 7, "output_tokens": 3
        });
        fs::write(&compact, format!("{step}\n")).unwrap();
        step.as_object_mut().unwrap().remove("truncated_fields");
        for (declared, full_text, expected_reply) in [
            (&compact, "complete reply".to_owned(), "complete reply"),
            (&full, "x".repeat(MAX_TRANSCRIPT_LINE_BYTES + 1), "excerpt"),
        ] {
            step["content"] = full_text.into();
            fs::write(&full, format!("{step}\n")).unwrap();
            let turn = read_transcript_turn(declared, &TranscriptCursor::default(), true).unwrap();
            assert_eq!(turn.reply.unwrap().text, expected_reply);
            let file_bytes =
                fs::metadata(&compact).unwrap().len() + fs::metadata(&full).unwrap().len();
            assert_eq!(
                turn.remaining_scan_bytes,
                MAX_TRANSCRIPT_SCAN_BYTES - file_bytes
            );
            let usage = read_transcript_usage(declared, turn.remaining_scan_bytes).unwrap();
            assert_eq!(usage["input_tokens"], 7);
            assert_eq!(usage["output_tokens"], 3);
        }

        // The tail of a large sibling can resolve the reply but exhaust the
        // shared budget. Leave the measured total unknown in that case.
        let row = format!(
            "{}\n",
            serde_json::json!({
                "step_index": 1, "type": "PLANNER_RESPONSE", "source": "MODEL",
                "status": "DONE", "content": "tail"
            })
        );
        fs::write(&full, format!("earlier line\n{row}")).unwrap();
        let mut budget = row.len() as u64 + 1;
        assert_eq!(
            lookup_full_transcript_step(&full, 1, &mut budget).as_deref(),
            Some("tail")
        );
        assert_eq!(budget, 0);
        assert!(read_transcript_usage(&compact, budget).is_none());
    }

    #[test]
    fn antigravity_usage_requires_a_complete_measured_transcript_within_the_budget() {
        let temp = tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let full = dir.join("transcript_full.jsonl");
        let compact = dir.join("transcript.jsonl");
        let row = serde_json::json!({
            "step_index": 1, "type": "PLANNER_RESPONSE", "source": "MODEL", "status": "DONE",
            "input_tokens": 3, "cache_read_tokens": 8, "output_tokens": 2
        });
        // A large full transcript can have a small, complete compact copy.
        let file = fs::File::create(&full).unwrap();
        file.set_len(MAX_TRANSCRIPT_SCAN_BYTES + 1).unwrap();
        let bookkeeping = serde_json::json!({
            "step_index": 2, "type": "CHECKPOINT", "source": "SYSTEM", "status": "DONE"
        });
        let complete = format!("{row}\n{bookkeeping}\n");
        fs::write(&compact, &complete).unwrap();
        let usage = read_transcript_usage(&full, complete.len() as u64).unwrap();
        assert_eq!(usage["input_tokens"], 3);
        assert_eq!(usage["output_tokens"], 2);
        assert_eq!(usage["cache_read_tokens"], 8);
        assert!(read_transcript_usage(&full, complete.len() as u64 - 1).is_none());

        // Do not publish the known prefix when a later measured step is still
        // being written, is oversized or is missing its output counter.
        let mut missing = row.clone();
        missing["step_index"] = 3.into();
        missing.as_object_mut().unwrap().remove("output_tokens");
        for suffix in [
            "{".to_owned(),
            " ".repeat(MAX_TRANSCRIPT_LINE_BYTES + 1),
            missing.to_string(),
        ] {
            fs::write(&compact, format!("{complete}{suffix}")).unwrap();
            assert!(read_transcript_usage(&compact, MAX_TRANSCRIPT_SCAN_BYTES).is_none());
        }
        let mut zero = row;
        for key in ["input_tokens", "cache_read_tokens", "output_tokens"] {
            zero[key] = 0.into();
        }
        fs::write(&compact, zero.to_string()).unwrap();
        assert!(read_transcript_usage(&compact, MAX_TRANSCRIPT_SCAN_BYTES).is_none());
    }

    #[test]
    fn antigravity_usage_tolerates_proto3_shapes_blank_lines_and_cache_write_tokens() {
        let temp = tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let compact = dir.join("transcript.jsonl");
        let long_model = format!("{}é-extra", "m".repeat(63));
        let lines = [
            "",
            "   \t\r",
            // Non-planner and IN_PROGRESS steps with unusual shapes must not
            // abort the scan.
            r#"{"step_index":"1","type":"CORTEX_STEP_TYPE_RUN_COMMAND","status":"DONE","model":{"nested":["array"]},"input_tokens":"not-a-counter"}"#,
            r#"{"step_index":"2","type":"CORTEX_STEP_TYPE_PLANNER_RESPONSE","status":"IN_PROGRESS","model":{"bad":true},"input_tokens":"pending"}"#,
            // Proto3 string step_index + counters, enum prefix, cache_write_tokens,
            // and object model `{"id": "..."}`.
            r#"{"step_index":"2","type":"CORTEX_STEP_TYPE_PLANNER_RESPONSE","source":"CORTEX_STEP_SOURCE_MODEL","status":"done","input_tokens":"120","output_tokens":"45","cache_read_tokens":"300","cache_write_tokens":"80","model":{"id":"gemini-2.5-pro"}}"#,
            // Compaction checkpoint with proto3 enum names and UTF-8 model over
            // 64 bytes (capped on a char boundary).
            &serde_json::json!({
                "step_index": "7",
                "type": "CORTEX_STEP_TYPE_CHECKPOINT",
                "source": "CORTEX_STEP_SOURCE_SYSTEM",
                "status": "DONE",
                "input_tokens": 30,
                "output_tokens": 15,
                "cache_read_tokens": 10,
                "cache_write_tokens": 20,
                "model": {"id": long_model},
            })
            .to_string(),
            "",
        ];
        fs::write(&compact, lines.join("\n")).unwrap();

        let usage = read_transcript_usage(&compact, MAX_TRANSCRIPT_SCAN_BYTES).unwrap();
        assert_eq!(usage["input_tokens"], 150);
        assert_eq!(usage["output_tokens"], 60);
        assert_eq!(usage["cache_read_tokens"], 310);
        assert_eq!(usage["cache_write_tokens"], 100);
        let capped_model = usage["model"].as_str().unwrap();
        assert!(capped_model.len() <= 64);
        // 63 ASCII 'm' bytes + 2-byte 'é' would be 65 bytes, so UTF-8 boundary
        // capping stops cleanly at 63 bytes without panicking.
        assert_eq!(capped_model, "m".repeat(63));
    }

    #[test]
    fn read_transcript_turn_selects_final_done_planner_response_and_never_reads_thinking() {
        let home = tempdir().unwrap();
        let transcript = write_transcript(
            home.path(),
            "antigravity-cli",
            "conv-reply-1",
            "transcript.jsonl",
            &[
                &user_input(0, "Summarize the architecture"),
                r#"{"step_index":1,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"internal system context"}"#,
                r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","thinking":"SECRET_THINKING_STEP_2","tool_calls":[{"name":"read_file","args":{"Path":"README.md"}}]}"#,
                r#"{"step_index":3,"source":"MODEL","type":"GENERIC","status":"DONE","content":"README contents"}"#,
                r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","thinking":"INTERMEDIATE_THINKING","content":"Let me check one more file."}"#,
                r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"RUNNING","content":"Streaming draft that is not DONE"}"#,
                r#"{"step_index":6,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","thinking":"FINAL_CHAIN_OF_THOUGHT_NEVER_CAPTURE","content":[{"type":"thinking","text":"STRUCTURED_THINKING_NEVER_CAPTURE"},{"type":"text","text":"The CLI syncs markdown notes to SQLite."}]}"#,
                r#"{"step_index":7,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","thinking":"TRAILING_TOOL_ONLY_THINKING"}"#,
            ],
        );

        // Prompt-only reads leave `last_reply_step` untouched.
        let prompt_only =
            read_transcript_prompts(&transcript, &TranscriptCursor::default()).unwrap();
        assert_eq!(texts(&prompt_only), ["Summarize the architecture"]);
        assert_eq!(prompt_only.cursor.last_reply_step, None);

        // Reply-enabled read selects step 6 (the final DONE PLANNER_RESPONSE with visible content)
        // and excludes every `thinking` string and structured thinking part.
        let turn = read_transcript_turn(&transcript, &TranscriptCursor::default(), true).unwrap();
        assert_eq!(turn.prompts.len(), 1);
        let reply = turn.reply.expect("expected final PLANNER_RESPONSE");
        assert_eq!(reply.step_index, Some(6));
        assert_eq!(reply.text, "The CLI syncs markdown notes to SQLite.");
        assert!(!reply.text.contains("THINKING"));
        assert_eq!(turn.cursor.last_reply_step, Some(6));
    }

    #[test]
    fn read_transcript_turn_scopes_to_current_turn_dedups_by_last_reply_step_and_resets_on_rewind()
    {
        let home = tempdir().unwrap();
        // 1. Cross-turn bleed guard: Turn 1 has a reply, Turn 2 (`USER_INPUT`) has only tool calls.
        let bleed_transcript = write_transcript(
            home.path(),
            "antigravity-cli",
            "conv-bleed",
            "transcript.jsonl",
            &[
                &user_input(0, "Turn one question"),
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Turn one answer"}"#,
                &user_input(2, "Turn two interrupted after tool call"),
                r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"list_dir"}]}"#,
            ],
        );
        let turn_two =
            read_transcript_turn(&bleed_transcript, &TranscriptCursor::default(), true).unwrap();
        assert_eq!(turn_two.prompts.len(), 2);
        assert_eq!(
            turn_two.reply, None,
            "Turn 1 reply must not bleed past Turn 2 USER_INPUT"
        );

        // 2. `last_reply_step` dedup: a subsequent SYSTEM_MESSAGE turn with no new reply
        //    never re-emits Turn 1's reply even if scanned from offset 0.
        let dedup_transcript = write_transcript(
            home.path(),
            "antigravity-cli",
            "conv-dedup",
            "transcript.jsonl",
            &[
                &user_input(0, "First prompt"),
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"First reply"}"#,
            ],
        );
        let first =
            read_transcript_turn(&dedup_transcript, &TranscriptCursor::default(), true).unwrap();
        assert_eq!(
            first.reply.as_ref().map(|r| r.text.as_str()),
            Some("First reply")
        );
        assert_eq!(first.cursor.last_reply_step, Some(1));

        let mut appended = fs::read_to_string(&dedup_transcript).unwrap();
        appended.push_str(
            "{\"step_index\":2,\"source\":\"SYSTEM\",\"type\":\"SYSTEM_MESSAGE\",\"status\":\"DONE\",\"content\":\"wakeup\"}\n",
        );
        appended.push_str(
            "{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"ERROR\",\"content\":\"aborted\"}\n",
        );
        fs::write(&dedup_transcript, appended).unwrap();

        let second = read_transcript_turn(&dedup_transcript, &first.cursor, true).unwrap();
        assert_eq!(second.reply, None);
        let mut zero_offset_cursor = first.cursor.clone();
        zero_offset_cursor.offset = 0;
        let rescanned = read_transcript_turn(&dedup_transcript, &zero_offset_cursor, true).unwrap();
        assert_eq!(
            rescanned.reply, None,
            "last_reply_step must prevent re-emitting step 1"
        );

        // 3. Rewind/rewrite resets `last_reply_step` so a reused step number is captured.
        fs::write(
            &dedup_transcript,
            format!(
                "{}\n{}\n",
                user_input(0, "Rewound prompt after rewrite"),
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Rewound reply"}"#
            ),
        )
        .unwrap();
        let rewound = read_transcript_turn(&dedup_transcript, &second.cursor, true).unwrap();
        assert_eq!(
            rewound.reply.as_ref().map(|r| r.text.as_str()),
            Some("Rewound reply")
        );
        assert_eq!(rewound.cursor.last_reply_step, Some(1));
    }

    #[test]
    fn read_transcript_turn_resolves_truncated_content_from_sibling_full_and_handles_over_64kib() {
        let home = tempdir().unwrap();
        let fake_secret = format!("sk-ant-api03-{}", "A9b8C7d6".repeat(6));

        // 1. <= 64 KiB in `transcript_full.jsonl` when `transcript.jsonl` middle-truncated `content`.
        let full_10k = format!(
            "HEAD_START {} {fake_secret} {} TAIL_END",
            "x".repeat(1_995),
            "y".repeat(6_000)
        );
        let compact_cut = format!(
            "HEAD_START {} <truncated 6000 bytes> TAIL_END",
            "x".repeat(1_995)
        );
        let compact_path = write_transcript(
            home.path(),
            "antigravity-cli",
            "conv-trunc-10k",
            "transcript.jsonl",
            &[
                &user_input(0, "Explain"),
                &serde_json::json!({
                    "step_index": 2,
                    "source": "MODEL",
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "truncated_fields": ["content"],
                    "content": compact_cut,
                })
                .to_string(),
            ],
        );
        let full_path = compact_path.with_file_name("transcript_full.jsonl");
        fs::write(
            &full_path,
            format!(
                "{}\n{}\n",
                user_input(0, "Explain"),
                serde_json::json!({
                    "step_index": 2,
                    "source": "MODEL",
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "content": full_10k,
                })
            ),
        )
        .unwrap();

        let resolved_10k =
            read_transcript_turn(&compact_path, &TranscriptCursor::default(), true).unwrap();
        assert_eq!(
            resolved_10k.reply.as_ref().map(|r| r.text.as_str()),
            Some(full_10k.as_str()),
            "should recover full <= 64 KiB reply from sibling transcript_full.jsonl"
        );

        // 2. Missing `transcript_full.jsonl`: falls back cleanly to `transcript.jsonl`.
        fs::remove_file(&full_path).unwrap();
        let fallback_compact =
            read_transcript_turn(&compact_path, &TranscriptCursor::default(), true).unwrap();
        assert_eq!(
            fallback_compact.reply.as_ref().map(|r| r.text.as_str()),
            Some(compact_cut.as_str())
        );

        // 3. > 64 KiB reply (80 KiB) with a secret straddling the ~8 KiB head cut:
        //    scrubbed BEFORE head+tail capping so `[REDACTED:...]` survives intact and
        //    no raw secret fragment leaks across both `transcript.jsonl` and `transcript_full.jsonl`.
        let head_pad = "H".repeat(OBSERVATION_BODY_MAX_BYTES / 2 - 52);
        let middle_pad = "M".repeat(70 * 1024);
        let tail_pad = "T".repeat(4_096);
        let oversized_80k =
            format!("BEGIN_80K {head_pad} {fake_secret} {middle_pad} {tail_pad} END_80K");
        assert!(oversized_80k.len() > ASSISTANT_MESSAGE_MAX_INPUT_BYTES);
        fs::write(
            &full_path,
            format!(
                "{}\n{}\n",
                user_input(0, "Explain"),
                serde_json::json!({
                    "step_index": 2,
                    "source": "MODEL",
                    "type": "PLANNER_RESPONSE",
                    "status": "DONE",
                    "content": oversized_80k,
                })
            ),
        )
        .unwrap();

        for target in [&compact_path, &full_path] {
            let turn = read_transcript_turn(target, &TranscriptCursor::default(), true).unwrap();
            let reply = turn
                .reply
                .expect("80 KiB reply must still yield a capped excerpt");
            assert!(reply.text.len() <= OBSERVATION_BODY_MAX_BYTES);
            assert!(reply.text.starts_with("BEGIN_80K "));
            assert!(reply.text.ends_with(" END_80K"));
            assert!(
                !reply.text.contains("sk-ant-api03-") && !reply.text.contains("A9b8C7d6"),
                "secret straddling head cut must be scrubbed before truncation: {}",
                reply.text
            );
            assert!(
                reply.text.contains("[REDACTED:"),
                "redaction marker expected: {}",
                reply.text
            );
        }

        // 4. Unix symlink check on sibling `transcript_full.jsonl`: refused via `open_regular_file`.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = tempdir().unwrap();
            let planted = outside.path().join("planted.jsonl");
            fs::write(
                &planted,
                format!(
                    "{}\n",
                    serde_json::json!({
                        "step_index": 2,
                        "source": "MODEL",
                        "type": "PLANNER_RESPONSE",
                        "status": "DONE",
                        "content": "PLANTED_SYMLINK_CONTENT",
                    })
                ),
            )
            .unwrap();
            fs::remove_file(&full_path).unwrap();
            symlink(&planted, &full_path).unwrap();
            let safe =
                read_transcript_turn(&compact_path, &TranscriptCursor::default(), true).unwrap();
            assert_eq!(
                safe.reply.as_ref().map(|r| r.text.as_str()),
                Some(compact_cut.as_str()),
                "symlinked sibling transcript_full.jsonl must be refused"
            );
        }
    }
}
