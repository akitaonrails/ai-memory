//! Assistant-message capture plumbing (issue #196).
//!
//! Some agent harnesses attach the assistant's final turn to their `Stop`
//! lifecycle event — Claude Code sends it as a top-level `last_assistant_message`
//! string. That text is high-value for recall but privacy-sensitive: it can
//! quote code, secrets, or content from paths ai-memory never sees. Capturing
//! it is therefore an explicit, double opt-in feature (server config +
//! `install-hooks --capture-assistant`).
//!
//! This module owns the single source of truth for WHICH raw field carries the
//! assistant message per agent/event, the unconditional strip that keeps that
//! raw field off the local spool, the wire, tracing, and storage, and the
//! opt-in path that re-introduces a sanitized, capped excerpt: the client-side
//! [`transform_for_client`] and the server-side [`apply_assistant_backstop`].

use ai_memory_core::{
    AgentKind, OBSERVATION_BODY_MAX_BYTES, Sanitizer, truncate_utf8_bytes_head_tail,
};
use serde::{Deserialize, Serialize};

use crate::payload::{HookEnvelope, HookEvent, abnormal_turn_end};

/// Synthetic body key carrying the opt-in, sanitized assistant excerpt from the
/// client to the server. Distinct from the raw `last_assistant_message` field,
/// which is always stripped: this one is the deliberate, capped protocol.
pub const ASSISTANT_MARKER_KEY: &str = "_ai_memory_assistant";

/// Protocol version for the opt-in `_ai_memory_assistant` body marker the client
/// attaches when capture is enabled. Bumping it invalidates markers a stale
/// server would otherwise trust.
pub const ASSISTANT_PROTOCOL_VERSION: u8 = 1;

/// Hard ceiling on the raw assistant-message string the client reads before
/// sanitizing/truncating. Oversized input is treated as absent.
pub const ASSISTANT_MESSAGE_MAX_INPUT_BYTES: usize = 64 * 1024;

/// Default byte cap on the sanitized excerpt the opt-in path persists. Kept
/// equal to `truncate_excerpt`'s existing 2 KB excerpt contract so Stop bodies
/// do not become a second, larger excerpt norm unless the operator raises
/// `assistant_excerpt_max_bytes` (#2118). The server enforces the configured
/// value, clamped to [`OBSERVATION_BODY_MAX_BYTES`], in
/// [`apply_assistant_backstop`].
pub const ASSISTANT_EXCERPT_MAX_BYTES: usize = 2_000;

/// Every raw top-level field name known to carry an assistant message across
/// supported agents. The unconditional strip removes each of these; the closed
/// per-agent table below decides which is a *candidate* for opt-in capture. The
/// union is kept tiny on purpose — one entry per distinct wire spelling.
///
/// Gemini CLI's `AfterAgent` names the model's final reply `prompt_response`
/// (<https://github.com/google-gemini/gemini-cli/blob/5a5c7180ff3f0a02511f54b54db7f228d4982a30/docs/hooks/reference.md#L163-L175>).
/// It is stripped like the rest and is no capture candidate.
const ASSISTANT_MESSAGE_FIELDS: &[&str] = &["last_assistant_message", "prompt_response"];

/// The raw field that carries the assistant's final message for `(agent, event)`,
/// or `None` when the pair has no verified assistant-message field.
///
/// Closed table: Claude Code, Codex, OpenCode, Pi, OMP, Junie, and Antigravity CLI support
/// `Stop` capture. Extend deliberately — a new entry opts an agent/event into
/// capture and MUST have its field name present in [`ASSISTANT_MESSAGE_FIELDS`]
/// so the strip covers it (enforced by `closed_table_fields_are_all_stripped`).
///
/// Codex's `Stop` hook payload carries `last_assistant_message` (verified on
/// codex-cli 0.154.0, #743) — the same spelling Claude Code uses, so no new
/// entry in [`ASSISTANT_MESSAGE_FIELDS`] is needed. Codex has no `SubagentStop`
/// in its supported event vocabulary, so only `(Codex, Stop)` is added.
///
/// Pi has no raw assistant field on its `agent_end` (→ `Stop`) payload; its
/// extension reads the final `role: "assistant"` message from the session
/// (`ctx.sessionManager.getEntries()`, Pi's `session-format.md`) and funnels it
/// through the native `ai-memory hook --agent pi --capture-assistant` under the
/// same `last_assistant_message` spelling, so the Rust sanitizer boundary runs
/// before the text reaches the wire (#2240). No new strip field is needed.
/// OMP uses the same native path for the current turn's visible text (#3128).
///
/// Antigravity CLI (`agy` 1.5+) also carries no reply field on its `Stop`
/// payload; the native hook reads the turn's final `PLANNER_RESPONSE.content`
/// from the validated conversation transcript inside the spool gate and passes
/// it through [`transform_for_client`] under `last_assistant_message` only when
/// [`crate::antigravity::stop_is_turn_checkpoint`] holds (#2581).
#[must_use]
pub fn assistant_message_field(agent: AgentKind, event: HookEvent) -> Option<&'static str> {
    match (agent, event) {
        (
            AgentKind::ClaudeCode
            | AgentKind::Codex
            | AgentKind::OpenCode
            | AgentKind::Omp
            | AgentKind::Pi
            | AgentKind::AntigravityCli
            | AgentKind::Junie,
            HookEvent::Stop,
        ) => Some("last_assistant_message"),
        _ => None,
    }
}

/// Whether a `Stop` payload ended a completed, normal turn eligible for
/// assistant-message capture. Failed or interrupted turns are excluded across
/// all agents, and Antigravity `Stop` additionally requires
/// [`crate::antigravity::stop_is_turn_checkpoint`] (`fullyIdle == true`, no
/// `error`, normal `terminationReason`).
#[must_use]
fn assistant_capture_turn_eligible(agent: AgentKind, raw: &serde_json::Value) -> bool {
    abnormal_turn_end(agent, raw).is_none()
        && (agent != AgentKind::AntigravityCli || crate::antigravity::stop_is_turn_checkpoint(raw))
}

/// The opt-in assistant-capture wire protocol carried in the body under
/// [`ASSISTANT_MARKER_KEY`]. `deny_unknown_fields` + the explicit version gate
/// means a malformed or future-versioned marker is rejected (dropped, never
/// persisted) rather than partially trusted.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantCaptureProtocol {
    /// Wire version. Must equal [`ASSISTANT_PROTOCOL_VERSION`].
    pub version: u8,
    /// Client-sanitized, byte-capped assistant excerpt. The server re-scrubs it
    /// with its configured `Sanitizer` at the persistence boundary.
    pub excerpt: String,
}

impl AssistantCaptureProtocol {
    /// Parse a marker value, accepting only the current protocol version. Any
    /// unknown field, wrong type, or version mismatch yields `None`.
    #[must_use]
    fn parse(value: &serde_json::Value) -> Option<Self> {
        let parsed: Self = serde_json::from_value(value.clone()).ok()?;
        (parsed.version == ASSISTANT_PROTOCOL_VERSION).then_some(parsed)
    }
}

/// Outcome of the client-side assistant transform.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ClientAssistantTransform {
    /// The raw JSON was mutated (raw field removed and/or protocol spliced in),
    /// so the caller must reserialize the spool/wire payload.
    pub changed: bool,
    /// A valid protocol was spliced in, so the caller appends
    /// `&capture_assistant=1` to the event URL.
    pub captured: bool,
}

/// Client-side transform for an install that opted into assistant capture.
///
/// Reads the candidate assistant message for `(agent, event)`, unconditionally
/// strips the raw field, and — when the value is a non-empty, in-bounds string —
/// sanitizes it with the built-in `Sanitizer`, retains its beginning and ending
/// within [`OBSERVATION_BODY_MAX_BYTES`] on UTF-8 boundaries, and splices the versioned
/// [`AssistantCaptureProtocol`] into the body under [`ASSISTANT_MARKER_KEY`].
///
/// The client cuts at the largest cap the server can be configured with, not
/// at the 2 KB default, because it cannot know the server's setting; the
/// server's [`apply_assistant_backstop`] decides what is stored (#2118).
///
/// Scrub happens BEFORE truncation (a secret straddling the cap must be redacted
/// before it can be cut). Non-string, empty, or oversized values yield no
/// protocol — the raw field is still stripped, so the event degrades to an empty
/// Stop rather than leaking anything.
pub fn transform_for_client(
    raw: &mut serde_json::Value,
    agent: AgentKind,
    event: HookEvent,
) -> ClientAssistantTransform {
    // Read the eligible value BEFORE stripping removes the field. A failed
    // turn's `last_assistant_message` is the harness's rendered error text,
    // not a reply (Claude Code and Qwen Code `StopFailure`), and an
    // interrupted turn has no reply, so neither is a candidate.
    let reply_field = assistant_message_field(agent, event)
        .filter(|_| assistant_capture_turn_eligible(agent, raw));
    let candidate = reply_field.and_then(|field| {
        raw.as_object()
            .and_then(|object| object.get(field))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= ASSISTANT_MESSAGE_MAX_INPUT_BYTES)
            .map(str::to_string)
    });

    let mut changed = strip_assistant_message_raw(raw);

    let Some(value) = candidate else {
        return ClientAssistantTransform {
            changed,
            captured: false,
        };
    };
    let scrubbed = Sanitizer::builtin().scrub(&value);
    let excerpt = truncate_utf8_bytes_head_tail(&scrubbed, OBSERVATION_BODY_MAX_BYTES);
    if excerpt.is_empty() {
        return ClientAssistantTransform {
            changed,
            captured: false,
        };
    }
    let protocol = AssistantCaptureProtocol {
        version: ASSISTANT_PROTOCOL_VERSION,
        excerpt,
    };
    let mut captured = false;
    if let Some(object) = raw.as_object_mut()
        && let Ok(marker) = serde_json::to_value(&protocol)
    {
        object.insert(ASSISTANT_MARKER_KEY.to_string(), marker);
        changed = true;
        captured = true;
    }
    ClientAssistantTransform { changed, captured }
}

/// Server-side backstop for the opt-in assistant excerpt (#196).
///
/// Always consumes the [`ASSISTANT_MARKER_KEY`] from `env.raw` so it can never
/// persist. Populates `env.body_excerpt` with the excerpt ONLY when every gate
/// holds: the server enabled capture, the client requested it (`capture_assistant`
/// query flag), the agent/event is a supported candidate, and the marker parses
/// as a current-version protocol with a non-empty excerpt. Any failure leaves
/// `body_excerpt` as `None` — an empty Stop — so a forged or stale marker cannot
/// inject content. Infallible: never returns an error, so a capture decision can
/// never turn into a batch fail-fast.
///
/// `max_bytes` is the server's `assistant_excerpt_max_bytes` (#2118), clamped
/// here to [`OBSERVATION_BODY_MAX_BYTES`]. A cap too small to keep any text
/// leaves the Stop empty.
pub fn apply_assistant_backstop(env: &mut HookEnvelope, server_enabled: bool, max_bytes: usize) {
    // Consume the marker unconditionally: it must never survive into the stored
    // raw, whether or not the gates below accept it.
    let marker = env
        .raw
        .as_object_mut()
        .and_then(|object| object.remove(ASSISTANT_MARKER_KEY));

    let eligible = server_enabled
        && env.capture_assistant_requested
        && assistant_message_field(env.agent, env.event).is_some()
        && assistant_capture_turn_eligible(env.agent, &env.raw);
    if !eligible {
        return;
    }
    if let Some(marker) = marker
        && let Some(protocol) = AssistantCaptureProtocol::parse(&marker)
        && !protocol.excerpt.is_empty()
    {
        // Re-enforce the excerpt cap at the persistence boundary — never trust
        // the client's length. Symmetric to the server re-scrub in `process()`:
        // a forged or buggy client that satisfies the gates cannot inject an
        // oversized Stop body (the request body limit alone is 10 MiB). The
        // client sends up to the 16 KiB ceiling, so this is the authoritative
        // cut where the configured cap (#2118) is applied. Head-and-tail, so the
        // stored excerpt keeps the reply's beginning and its final result rather
        // than only the tail.
        let cap = max_bytes.min(OBSERVATION_BODY_MAX_BYTES);
        let excerpt = truncate_utf8_bytes_head_tail(&protocol.excerpt, cap);
        if !excerpt.is_empty() {
            env.body_excerpt = Some(excerpt);
            // The durable body must honor the same cap (#2998).
            env.assistant_excerpt_cap = Some(cap);
        }
    }
}

/// Unconditionally remove every known assistant-message field from a raw hook
/// payload's top-level object, returning whether anything was removed.
///
/// This is a defense applied on BOTH sides of the wire (client pre-spool and
/// server pre-envelope) and for EVERY agent/event, not just the supported pair:
/// a raw assistant-message field must never reach the spool, the wire, tracing,
/// or storage unless the explicit opt-in path re-introduces it as a sanitized,
/// capped excerpt. Only top-level keys are inspected — the same scope
/// as `body_is_subagent`, and where every supported harness places the field.
pub fn strip_assistant_message_raw(raw: &mut serde_json::Value) -> bool {
    let Some(object) = raw.as_object_mut() else {
        return false;
    };
    let mut removed = false;
    for field in ASSISTANT_MESSAGE_FIELDS {
        if object.remove(*field).is_some() {
            removed = true;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Adding an agent must not implicitly allow other lifecycle events.
    #[test]
    fn only_supported_stop_events_are_capture_candidates() {
        let events = [
            HookEvent::SessionStart,
            HookEvent::UserPrompt,
            HookEvent::PreToolUse,
            HookEvent::PostToolUse,
            HookEvent::PreCompact,
            HookEvent::PostCompaction,
            HookEvent::Notification,
            HookEvent::Stop,
            HookEvent::SessionEnd,
            HookEvent::SubagentStart,
            HookEvent::SubagentStop,
            HookEvent::Other,
        ];
        for agent in AgentKind::ALL {
            for event in events {
                let expected = matches!(
                    agent,
                    AgentKind::ClaudeCode
                        | AgentKind::Codex
                        | AgentKind::OpenCode
                        | AgentKind::Omp
                        | AgentKind::Pi
                        | AgentKind::AntigravityCli
                        | AgentKind::Junie
                ) && event == HookEvent::Stop;
                assert_eq!(
                    assistant_message_field(agent, event).is_some(),
                    expected,
                    "agent={agent:?} event={event:?}"
                );
            }
        }
    }

    /// The strip must cover every field the closed table can name, or an opted-in
    /// agent/event could carry a raw field the strip misses.
    #[test]
    fn closed_table_fields_are_all_stripped() {
        let events = [
            HookEvent::SessionStart,
            HookEvent::UserPrompt,
            HookEvent::PreToolUse,
            HookEvent::PostToolUse,
            HookEvent::PreCompact,
            HookEvent::PostCompaction,
            HookEvent::Notification,
            HookEvent::Stop,
            HookEvent::SessionEnd,
            HookEvent::SubagentStart,
            HookEvent::SubagentStop,
            HookEvent::Other,
        ];
        for agent in AgentKind::ALL {
            for event in events {
                if let Some(field) = assistant_message_field(agent, event) {
                    assert!(
                        ASSISTANT_MESSAGE_FIELDS.contains(&field),
                        "closed-table field {field:?} is not in the strip set"
                    );
                }
            }
        }
    }

    /// The strip is unconditional: it removes the raw field regardless of agent
    /// and reports the removal, so a client that never verified the agent still
    /// cannot leak it.
    #[test]
    fn strip_removes_field_and_reports_change() {
        let mut raw = serde_json::json!({
            "session_id": "s1",
            "last_assistant_message": "SENTINEL_ASSISTANT_MESSAGE",
        });
        assert!(strip_assistant_message_raw(&mut raw));
        assert!(raw.get("last_assistant_message").is_none());
        assert_eq!(raw.get("session_id").and_then(|v| v.as_str()), Some("s1"));
    }

    /// Gemini CLI's `AfterAgent` reply goes the same way as Claude Code's.
    #[test]
    fn strip_removes_geminis_prompt_response() {
        let mut raw = serde_json::json!({
            "session_id": "g1",
            "hook_event_name": "AfterAgent",
            "prompt": "explain the parser",
            "prompt_response": "SENTINEL_ASSISTANT_MESSAGE",
            "stop_hook_active": false,
        });
        assert!(strip_assistant_message_raw(&mut raw));
        assert!(raw.get("prompt_response").is_none());
        assert_eq!(raw["prompt"], "explain the parser");
        assert_eq!(raw["stop_hook_active"], false);
    }

    #[test]
    fn strip_is_noop_when_absent_or_not_object() {
        let mut without = serde_json::json!({"session_id": "s1"});
        assert!(!strip_assistant_message_raw(&mut without));
        assert_eq!(without, serde_json::json!({"session_id": "s1"}));

        let mut array = serde_json::json!(["last_assistant_message"]);
        assert!(!strip_assistant_message_raw(&mut array));
        assert_eq!(array, serde_json::json!(["last_assistant_message"]));
    }

    fn stop_env(raw: serde_json::Value, requested: bool) -> HookEnvelope {
        HookEnvelope::from_query_and_body(
            crate::payload::HookQuery {
                event: "stop".into(),
                agent: Some("claude-code".into()),
                capture_assistant: requested.then(|| "1".to_string()),
                ..Default::default()
            },
            raw,
        )
    }

    #[test]
    fn client_transform_splices_sanitized_capped_excerpt() {
        let mut raw = serde_json::json!({
            "session_id": "s1",
            "last_assistant_message": "fixed the bug"
        });
        let out = transform_for_client(&mut raw, AgentKind::ClaudeCode, HookEvent::Stop);
        assert!(out.changed && out.captured);
        assert!(raw.get("last_assistant_message").is_none());
        let marker = raw.get(ASSISTANT_MARKER_KEY).expect("protocol spliced");
        let protocol = AssistantCaptureProtocol::parse(marker).expect("valid v1 protocol");
        assert_eq!(protocol.version, ASSISTANT_PROTOCOL_VERSION);
        assert_eq!(protocol.excerpt, "fixed the bug");
    }

    #[test]
    fn client_transform_scrubs_before_truncating() {
        // A built-in secret pattern must be redacted in the excerpt.
        let secret = "AKIA".to_string() + &"A".repeat(16); // AWS access key id shape
        let mut raw = serde_json::json!({ "last_assistant_message": format!("key {secret}") });
        let out = transform_for_client(&mut raw, AgentKind::ClaudeCode, HookEvent::Stop);
        assert!(out.captured);
        let excerpt = raw[ASSISTANT_MARKER_KEY]["excerpt"].as_str().unwrap();
        assert!(!excerpt.contains(&secret), "secret survived: {excerpt}");
        assert!(
            excerpt.contains("[REDACTED:aws_key]"),
            "not redacted: {excerpt}"
        );
    }

    #[test]
    fn client_selection_preserves_both_ends_and_omits_middle() {
        let beginning = "INITIAL_DECISION: inspect the parser.\n";
        let ending = "\nFINAL_RESULT: fixed the parser. PRIVATE_PROSE_LIMITATION";
        // Each filler run is ~9 KB, so the message clears the 16 KiB client
        // ceiling and the head-and-tail cut actually fires.
        let message = format!(
            "{beginning}{}OMITTED_MIDDLE_DECISION{}{ending}",
            "é🧪".repeat(1500),
            "é🧪".repeat(1500),
        );
        for agent in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::OpenCode] {
            let mut raw = serde_json::json!({
                "session_id": "same-session",
                "last_assistant_message": message,
            });
            assert!(transform_for_client(&mut raw, agent, HookEvent::Stop).captured);
            let excerpt = raw[ASSISTANT_MARKER_KEY]["excerpt"].as_str().unwrap();
            assert!(excerpt.starts_with(beginning), "{agent:?}");
            assert!(excerpt.ends_with(ending), "{agent:?}: final result lost");
            assert!(excerpt.contains("...[truncated "));
            assert!(!excerpt.contains("OMITTED_MIDDLE_DECISION"));
            assert!(excerpt.len() <= OBSERVATION_BODY_MAX_BYTES);
            assert!(std::str::from_utf8(excerpt.as_bytes()).is_ok());
            assert!(raw.get("last_assistant_message").is_none());
            assert_eq!(raw["session_id"], "same-session");
        }
    }

    #[test]
    fn client_selection_scrubs_secrets_across_both_cuts() {
        let secret = format!("AKIA{}", "Z".repeat(16));
        // The client cuts head-and-tail at the 16 KiB ceiling (the helper
        // reserves 48 bytes, leaving ~8168 at each end). A secret straddling
        // either cut must be gone, because scrubbing runs on the whole reply
        // before truncation; slicing first would leak a fragment.
        let total = 20_000;
        let half = (OBSERVATION_BODY_MAX_BYTES - 48) / 2;
        for start in [half - 10, total - half - 10] {
            let mut message = "x".repeat(total);
            message.replace_range(start - 1..start, " ");
            message.replace_range(start..start + secret.len(), &secret);
            message.replace_range(start + secret.len()..start + secret.len() + 1, " ");
            let mut raw = serde_json::json!({"last_assistant_message": message});
            assert!(transform_for_client(&mut raw, AgentKind::Codex, HookEvent::Stop).captured);
            let excerpt = raw[ASSISTANT_MARKER_KEY]["excerpt"].as_str().unwrap();
            assert!(!excerpt.contains("AKIA"), "secret prefix at {start}");
            assert!(!excerpt.contains('Z'), "secret suffix at {start}");
            assert!(excerpt.len() <= OBSERVATION_BODY_MAX_BYTES);
        }
    }

    #[test]
    fn client_transform_truncates_multibyte_within_cap() {
        let big = "é".repeat(OBSERVATION_BODY_MAX_BYTES); // 2 bytes each → 2x the cap
        let mut raw = serde_json::json!({ "last_assistant_message": big });
        let out = transform_for_client(&mut raw, AgentKind::ClaudeCode, HookEvent::Stop);
        assert!(out.captured);
        let excerpt = raw[ASSISTANT_MARKER_KEY]["excerpt"].as_str().unwrap();
        assert!(excerpt.len() <= OBSERVATION_BODY_MAX_BYTES, "over cap");
        assert!(
            excerpt.contains("...[truncated "),
            "truncation marker missing"
        );
        assert!(excerpt.starts_with('é') && excerpt.ends_with('é'));
        // Valid UTF-8 (no split codepoint): re-parsing as str succeeds by construction.
        assert!(std::str::from_utf8(excerpt.as_bytes()).is_ok());
    }

    #[test]
    fn client_transform_strips_but_omits_protocol_for_empty_or_oversized() {
        for value in ["", &"x".repeat(ASSISTANT_MESSAGE_MAX_INPUT_BYTES + 1)] {
            let mut raw = serde_json::json!({ "last_assistant_message": value });
            let out = transform_for_client(&mut raw, AgentKind::ClaudeCode, HookEvent::Stop);
            assert!(!out.captured, "value {:?} must not capture", value.len());
            assert!(
                raw.get("last_assistant_message").is_none(),
                "raw not stripped"
            );
            assert!(
                raw.get(ASSISTANT_MARKER_KEY).is_none(),
                "protocol spliced anyway"
            );
        }
    }

    #[test]
    fn client_transform_ignores_non_candidate_agent_event() {
        // A non-candidate (agent, event): a candidate agent on a non-Stop event.
        // The raw field is still stripped defensively, and no protocol is spliced.
        let mut raw = serde_json::json!({ "last_assistant_message": "hi" });
        let out = transform_for_client(&mut raw, AgentKind::Codex, HookEvent::PostToolUse);
        assert!(!out.captured);
        assert!(raw.get("last_assistant_message").is_none());
        assert!(raw.get(ASSISTANT_MARKER_KEY).is_none());
    }

    #[test]
    fn client_transform_captures_codex_stop() {
        // Codex Stop is now a candidate (#743): the assistant excerpt is captured
        // and the raw field removed, same as Claude Code.
        let mut raw = serde_json::json!({ "last_assistant_message": "codex done" });
        let out = transform_for_client(&mut raw, AgentKind::Codex, HookEvent::Stop);
        assert!(out.captured);
        assert!(raw.get("last_assistant_message").is_none());
        assert!(raw.get(ASSISTANT_MARKER_KEY).is_some());
    }

    #[test]
    fn client_transform_captures_opencode_stop_before_spooling() {
        let secret = "AKIA".to_string() + &"A".repeat(16);
        let mut raw = serde_json::json!({
            "last_assistant_message": format!("Completed work with {secret}"),
            "turn_checkpoint": true,
        });
        let out = transform_for_client(&mut raw, AgentKind::OpenCode, HookEvent::Stop);
        assert!(out.captured && out.changed);
        assert!(raw.get("last_assistant_message").is_none());
        assert!(!raw.to_string().contains(&secret));
        assert_eq!(raw["turn_checkpoint"], true);
        assert!(
            raw[ASSISTANT_MARKER_KEY]["excerpt"]
                .as_str()
                .unwrap()
                .contains("Completed work")
        );
    }

    /// Claude Code and Qwen Code put the rendered API error in
    /// `last_assistant_message` on `StopFailure`, which parses as a Stop. The
    /// client never takes it as the reply, and still strips it; an interrupted
    /// turn is no candidate either. A normal Stop still captures (control).
    #[test]
    fn client_transform_never_captures_a_failed_or_interrupted_turn() {
        for (agent, hook_event_name) in [
            (AgentKind::ClaudeCode, "StopFailure"),
            (AgentKind::Codex, "Interrupt"),
        ] {
            let mut raw = serde_json::json!({
                "hook_event_name": hook_event_name,
                "error": "rate_limit",
                "last_assistant_message": "API Error: Rate limit reached",
            });
            let out = transform_for_client(&mut raw, agent, HookEvent::Stop);
            assert!(!out.captured, "{hook_event_name}");
            assert!(raw.get("last_assistant_message").is_none(), "{raw}");
            assert!(raw.get(ASSISTANT_MARKER_KEY).is_none(), "{raw}");
        }
        let mut raw = serde_json::json!({
            "hook_event_name": "Stop",
            "last_assistant_message": "fixed the bug",
        });
        assert!(transform_for_client(&mut raw, AgentKind::ClaudeCode, HookEvent::Stop).captured);
    }

    /// A forged or stale marker on a `StopFailure` (a client that predates the
    /// check above) is consumed and refused: the failure body stays, and the
    /// error text is never stored as the reply.
    #[test]
    fn backstop_refuses_a_failed_turns_marker() {
        let protocol = serde_json::json!({
            "version": ASSISTANT_PROTOCOL_VERSION,
            "excerpt": "API Error: Rate limit reached",
        });
        let mut env = stop_env(
            serde_json::json!({
                "hook_event_name": "StopFailure",
                "error": "rate_limit",
                ASSISTANT_MARKER_KEY: protocol,
            }),
            true,
        );
        apply_assistant_backstop(&mut env, true, ASSISTANT_EXCERPT_MAX_BYTES);
        assert_eq!(env.body_excerpt.as_deref(), Some("error: rate_limit"));
        assert!(
            env.raw.get(ASSISTANT_MARKER_KEY).is_none(),
            "marker persisted"
        );
    }

    #[test]
    fn omp_stop_requires_both_opt_ins_and_preserves_the_session() {
        let mut raw = serde_json::json!({
            "sessionID": "omp-session",
            "last_assistant_message": "final answer",
        });
        assert!(transform_for_client(&mut raw, AgentKind::Omp, HookEvent::Stop).captured);
        assert!(raw.get("last_assistant_message").is_none());
        for (client, server) in [(false, true), (true, false), (true, true)] {
            let mut env = HookEnvelope::from_query_and_body(
                crate::payload::HookQuery {
                    agent: Some("omp".into()),
                    event: "stop".into(),
                    capture_assistant: client.then(|| "1".into()),
                    ..Default::default()
                },
                raw.clone(),
            );
            apply_assistant_backstop(&mut env, server, ASSISTANT_EXCERPT_MAX_BYTES);
            assert_eq!(env.raw["sessionID"], "omp-session");
            assert!(env.raw.get(ASSISTANT_MARKER_KEY).is_none());
            assert_eq!(
                env.body_excerpt.as_deref(),
                (client && server).then_some("final answer")
            );
        }
    }

    #[test]
    fn backstop_populates_body_when_all_gates_pass() {
        let mut raw = serde_json::json!({ "last_assistant_message": "done" });
        transform_for_client(&mut raw, AgentKind::ClaudeCode, HookEvent::Stop);
        let mut env = stop_env(raw, true);
        apply_assistant_backstop(&mut env, true, ASSISTANT_EXCERPT_MAX_BYTES);
        assert_eq!(env.body_excerpt.as_deref(), Some("done"));
        assert!(
            env.raw.get(ASSISTANT_MARKER_KEY).is_none(),
            "marker persisted"
        );
    }

    #[test]
    fn backstop_drops_when_server_off_or_flag_absent() {
        let make = || {
            let mut raw = serde_json::json!({ "last_assistant_message": "done" });
            transform_for_client(&mut raw, AgentKind::ClaudeCode, HookEvent::Stop);
            raw
        };
        // Server disabled.
        let mut env = stop_env(make(), true);
        apply_assistant_backstop(&mut env, false, ASSISTANT_EXCERPT_MAX_BYTES);
        assert!(env.body_excerpt.is_none());
        assert!(
            env.raw.get(ASSISTANT_MARKER_KEY).is_none(),
            "marker still consumed"
        );
        // Query flag absent (client did not request).
        let mut env = stop_env(make(), false);
        apply_assistant_backstop(&mut env, true, ASSISTANT_EXCERPT_MAX_BYTES);
        assert!(env.body_excerpt.is_none());
    }

    #[test]
    fn backstop_caps_oversized_excerpt_server_side() {
        // A forged/buggy client can satisfy the gates with an excerpt far above
        // the 2 KB cap (the client-side truncation is not trustworthy). The
        // server must re-enforce the cap at the persistence boundary.
        let huge = "a".repeat(ASSISTANT_EXCERPT_MAX_BYTES * 500);
        let raw = serde_json::json!({
            ASSISTANT_MARKER_KEY: { "version": 1, "excerpt": huge }
        });
        let mut env = stop_env(raw, true);
        apply_assistant_backstop(&mut env, true, ASSISTANT_EXCERPT_MAX_BYTES);
        let body = env.body_excerpt.expect("gates pass, body set");
        assert!(
            body.len() <= ASSISTANT_EXCERPT_MAX_BYTES,
            "server did not cap oversized excerpt: {} bytes",
            body.len()
        );
    }

    /// #2118: an operator who raised `assistant_excerpt_max_bytes` gets the
    /// longer excerpt stored instead of the 2 KB default.
    #[test]
    fn backstop_honors_configured_cap_above_default() {
        let long = "a".repeat(ASSISTANT_EXCERPT_MAX_BYTES * 3);
        let raw = serde_json::json!({
            ASSISTANT_MARKER_KEY: { "version": 1, "excerpt": long }
        });
        let mut env = stop_env(raw, true);
        apply_assistant_backstop(&mut env, true, 8_000);
        assert_eq!(env.body_excerpt.as_deref(), Some(long.as_str()));
    }

    /// #2118: the configured cap can never exceed the observation body limit.
    #[test]
    fn backstop_clamps_configured_cap_to_observation_body_max() {
        let huge = "a".repeat(OBSERVATION_BODY_MAX_BYTES * 2);
        let raw = serde_json::json!({
            ASSISTANT_MARKER_KEY: { "version": 1, "excerpt": huge }
        });
        let mut env = stop_env(raw, true);
        apply_assistant_backstop(&mut env, true, usize::MAX);
        let body = env.body_excerpt.expect("gates pass, body set");
        assert!(
            body.len() <= OBSERVATION_BODY_MAX_BYTES,
            "cap not clamped: {} bytes",
            body.len()
        );
    }

    /// #2118: a cap too small to hold any text leaves an empty Stop, never an
    /// empty-string body.
    #[test]
    fn backstop_with_zero_cap_stores_nothing() {
        let raw = serde_json::json!({
            ASSISTANT_MARKER_KEY: { "version": 1, "excerpt": "done" }
        });
        let mut env = stop_env(raw, true);
        apply_assistant_backstop(&mut env, true, 0);
        assert!(env.body_excerpt.is_none(), "{:?}", env.body_excerpt);
    }

    /// #2118: the client no longer cuts at the 2 KB default, so a larger server
    /// cap has text to keep. The server stays the authority on what is stored.
    #[test]
    fn client_transform_sends_up_to_observation_body_max() {
        let long = "a".repeat(ASSISTANT_EXCERPT_MAX_BYTES * 3);
        let mut raw = serde_json::json!({ "last_assistant_message": long });
        let out = transform_for_client(&mut raw, AgentKind::ClaudeCode, HookEvent::Stop);
        assert!(out.captured);
        assert_eq!(
            raw[ASSISTANT_MARKER_KEY]["excerpt"].as_str(),
            Some(long.as_str())
        );
    }

    #[test]
    fn backstop_rejects_forged_empty_and_bad_version() {
        for marker in [
            serde_json::json!({ "version": 1, "excerpt": "" }),
            serde_json::json!({ "version": 2, "excerpt": "future" }),
            serde_json::json!({ "version": 1, "excerpt": "x", "extra": true }),
            serde_json::json!({ "excerpt": "no version" }),
        ] {
            let raw = serde_json::json!({ ASSISTANT_MARKER_KEY: marker });
            let mut env = stop_env(raw, true);
            apply_assistant_backstop(&mut env, true, ASSISTANT_EXCERPT_MAX_BYTES);
            assert!(
                env.body_excerpt.is_none(),
                "forged marker accepted: {:?}",
                env.body_excerpt
            );
        }
    }

    #[test]
    fn backstop_ignores_non_stop_event() {
        let raw = serde_json::json!({
            ASSISTANT_MARKER_KEY: { "version": 1, "excerpt": "x" }
        });
        let mut env = HookEnvelope::from_query_and_body(
            crate::payload::HookQuery {
                event: "user-prompt-submit".into(),
                agent: Some("claude-code".into()),
                capture_assistant: Some("1".into()),
                ..Default::default()
            },
            raw,
        );
        apply_assistant_backstop(&mut env, true, ASSISTANT_EXCERPT_MAX_BYTES);
        assert!(env.body_excerpt.is_none());
    }

    #[test]
    fn antigravity_stop_requires_turn_checkpoint_on_client_and_server() {
        // Non-checkpoint Antigravity Stop payloads: rejected on BOTH client and
        // server (even with a forged `_ai_memory_assistant` marker), while
        // `abnormal_turn_end` stays `None` so non-assistant Stop titles are unchanged.
        for bad in [
            serde_json::json!({ "terminationReason": "NO_TOOL_CALL", "fullyIdle": false }),
            serde_json::json!({ "terminationReason": "NO_TOOL_CALL", "fullyIdle": true, "error": "rate_limit" }),
            serde_json::json!({ "terminationReason": "USER_CANCELLED", "fullyIdle": true }),
            serde_json::json!({ "terminationReason": "MAX_STEPS", "fullyIdle": true }),
            serde_json::json!({ "fullyIdle": true }),
        ] {
            assert_eq!(
                abnormal_turn_end(AgentKind::AntigravityCli, &bad),
                None,
                "abnormal_turn_end for AntigravityCli must stay unchanged: {bad}"
            );
            let mut client_raw = bad.clone();
            client_raw["last_assistant_message"] = serde_json::json!("should not capture");
            let out =
                transform_for_client(&mut client_raw, AgentKind::AntigravityCli, HookEvent::Stop);
            assert!(!out.captured, "client accepted non-checkpoint Stop: {bad}");
            assert!(client_raw.get("last_assistant_message").is_none());
            assert!(client_raw.get(ASSISTANT_MARKER_KEY).is_none());

            let mut server_raw = bad.clone();
            server_raw[ASSISTANT_MARKER_KEY] =
                serde_json::json!({ "version": 1, "excerpt": "forged excerpt" });
            let mut env = HookEnvelope::from_query_and_body(
                crate::payload::HookQuery {
                    event: "stop".into(),
                    agent: Some("antigravity-cli".into()),
                    capture_assistant: Some("1".into()),
                    ..Default::default()
                },
                server_raw,
            );
            apply_assistant_backstop(&mut env, true, ASSISTANT_EXCERPT_MAX_BYTES);
            assert!(
                env.body_excerpt.is_none(),
                "server accepted forged marker on non-checkpoint Stop: {bad}"
            );
            assert!(env.raw.get(ASSISTANT_MARKER_KEY).is_none());
        }

        // Positive controls: `NO_TOOL_CALL` and `TERMINATION_REASON_MODEL_STOP` with `fullyIdle: true`.
        for reason in ["NO_TOOL_CALL", "TERMINATION_REASON_MODEL_STOP"] {
            let mut raw = serde_json::json!({
                "terminationReason": reason,
                "fullyIdle": true,
                "last_assistant_message": "Completed turn summary."
            });
            let out = transform_for_client(&mut raw, AgentKind::AntigravityCli, HookEvent::Stop);
            assert!(out.captured, "checkpoint reason {reason} should capture");
            let mut env = HookEnvelope::from_query_and_body(
                crate::payload::HookQuery {
                    event: "stop".into(),
                    agent: Some("antigravity-cli".into()),
                    capture_assistant: Some("1".into()),
                    ..Default::default()
                },
                raw,
            );
            apply_assistant_backstop(&mut env, true, ASSISTANT_EXCERPT_MAX_BYTES);
            assert_eq!(env.body_excerpt.as_deref(), Some("Completed turn summary."));
        }
    }
}
