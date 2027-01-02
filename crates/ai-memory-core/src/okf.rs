//! Open Knowledge Format (OKF) v0.3 conformance and v0.2 compatibility.
//!
//! From 2.0 on, every wiki page is natively an OKF concept file: YAML
//! frontmatter with a non-empty `type`, trust/provenance/lifecycle keys
//! following the spec's actor, timestamp, and path conventions, and
//! ai-memory's own fields riding along as spec-safe extensions (§4.1:
//! "Consumers MUST NOT reject documents that contain unknown keys").
//!
//! Design: `docs/okf.md`.
//! Upstream specification: `open-knowledge-format/open-knowledge-format`,
//! `SPEC.md` (OKF v0.3; graduated from `GoogleCloudPlatform/knowledge-catalog`
//! `okf/SPEC.md`), specifically §3.1–§3.2 (reserved & non-concept files),
//! §4.1 (extensions), §5 / §5.1–§5.5 (timestamps, provenance, trust tiers,
//! `superseded_by`, `stale_after`), §6 / §6.2 (directory-relative and
//! `/`-prefixed paths), §7 (`human:`, `team:`, `process:`, `<producer>/<version>`
//! actors), §8.1 (preserved root `index.md` metadata), §9 (`log.md`), §12.1
//! (v0.2 bundle-root fallback), and §13 (changes from v0.2).
//!
//! Split matters here:
//!
//! - [`conform_frontmatter`] fills only keys that are **deterministic**
//!   for a given `(path, frontmatter)` — `type`, `generated.by`,
//!   `sources`, `stale_after`, `description`. Calling it twice yields
//!   identical bytes, so the store's identical-content idempotency
//!   check keeps working.
//! - `generated.at` is deliberately NOT set here: it changes per
//!   version, so the store stamps it only when content actually
//!   changed (see `upsert_page_in_tx`), comparing idempotency modulo
//!   [`strip_generated_at`].

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// OKF version this build writes into newly generated or exported root `index.md` files.
pub const OKF_VERSION: &str = "0.3";

/// OKF bundle versions accepted by bundle and `index.md` validation (`"0.2"` and `"0.3"`).
///
/// Keeping `"0.2"` accepted lets existing v0.2 bundles on disk or imported from
/// other tools validate without forcing an in-place rewrite (§12, §12.1).
pub const SUPPORTED_OKF_VERSIONS: &[&str] = &["0.2", "0.3"];

/// Non-concept community/repository Markdown filenames explicitly named in OKF
/// v0.3 §3.2 rule 2 (`README.md`, `AGENTS.md`, `CONTRIBUTING.md`, `SKILL.md`).
pub const NON_CONCEPT_DOC_FILENAMES: &[&str] =
    &["README.md", "AGENTS.md", "CONTRIBUTING.md", "SKILL.md"];

/// Returns `true` when `version` is a supported `okf_version` string (`"0.2"` or `"0.3"`).
#[must_use]
pub fn is_supported_okf_version(version: &str) -> bool {
    SUPPORTED_OKF_VERSIONS.contains(&version)
}

/// Parsed OKF actor per `open-knowledge-format` `SPEC.md` §7 ("Actor convention").
///
/// An actor uses either `<producer>/<version>` for agents/models/tools or
/// `<scheme>:<id>` (`human:`, `team:`, `process:`, or another producer scheme).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OkfActor<'a> {
    /// `human:<id>` — an individual person (the only form granting [`OkfTrustTier::HumanReviewed`]).
    Human(&'a str),
    /// `team:<id>` — a group of people (§7, §13.2; grants at most [`OkfTrustTier::MachineConfirmed`]).
    Team(&'a str),
    /// `process:<id>` — an automated process.
    Process(&'a str),
    /// `<scheme>:<id>` with any other scheme (§7: accepted and treated as non-human).
    OtherScheme {
        /// Lowercase scheme prefix before `:`.
        scheme: &'a str,
        /// Opaque identifier after `:`.
        id: &'a str,
    },
    /// `<producer>/<version>` — an agent, model, or tool.
    ProducerVersion {
        /// Producer or harness identifier before `/`.
        producer: &'a str,
        /// Version or model identifier after `/`.
        version: &'a str,
    },
}

/// Trust tier derived dynamically from a concept's `generated` and `verified`
/// frontmatter per OKF v0.3 §5.3 and §13.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OkfTrustTier {
    /// No current verification event (`verified` absent, empty, or all events older than `generated.at`).
    Unverified,
    /// At least one current verification event, from non-`human:` actors only (`team:`, `process:`, `<producer>/<version>`, etc.).
    MachineConfirmed,
    /// At least one current verification event from an individual `human:<id>` actor.
    HumanReviewed,
}

impl OkfTrustTier {
    /// Canonical OKF v0.3 §5.3 tier label (`"unverified"`, `"machine-confirmed"`, `"human-reviewed"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::MachineConfirmed => "machine-confirmed",
            Self::HumanReviewed => "human-reviewed",
        }
    }
}

/// Classification of a Markdown file inside an OKF v0.3 bundle (§3.1, §3.2, §8, §9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OkfMarkdownKind {
    /// Bundle-root `index.md` (§8, §8.1).
    RootIndex,
    /// Subdirectory `index.md` (§8; must carry no frontmatter).
    SubdirIndex,
    /// `log.md` at any depth (§3.1, §9; must carry no frontmatter).
    Log,
    /// Concept document with non-empty `type` frontmatter (§3.2 rule 1, §4).
    Concept,
    /// Non-reserved `.md` file without `type` (§3.2 rule 2, §11.1).
    NonConceptDoc,
}

/// Parse an OKF actor string per `SPEC.md` §5.1, §7, and §13.2.
///
/// Whichever separator (`:` vs `/`) appears first determines the grammar branch,
/// so both `process:ai-memory/3.7.0` (`<scheme>:<id>` with `/` inside `<id>`) and
/// `openai-compat/qwen3:32b` (`<producer>/<version>` with `:` inside `<version>`)
/// classify unambiguously, while URLs (`https://...`), bare names (`claude-code`),
/// whitespace, control characters, and empty halves are rejected.
#[must_use]
pub fn parse_okf_actor(raw: &str) -> Option<OkfActor<'_>> {
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let first_colon = raw.find(':');
    let first_slash = raw.find('/');
    let is_scheme_first = match (first_colon, first_slash) {
        (Some(_), None) => true,
        (Some(colon), Some(slash)) if colon < slash => true,
        (None, None) => return None,
        _ => false,
    };
    if is_scheme_first {
        let colon = first_colon.expect("colon present");
        let (scheme, id) = (&raw[..colon], &raw[colon + 1..]);
        if !is_valid_actor_scheme(scheme) || id.is_empty() || id.starts_with("//") {
            return None;
        }
        Some(match scheme {
            "human" => OkfActor::Human(id),
            "team" => OkfActor::Team(id),
            "process" => OkfActor::Process(id),
            _ => OkfActor::OtherScheme { scheme, id },
        })
    } else {
        let slash = first_slash.expect("slash present");
        let (producer, version) = (&raw[..slash], &raw[slash + 1..]);
        if !is_valid_producer_name(producer) || version.is_empty() || version.starts_with('/') {
            return None;
        }
        Some(OkfActor::ProducerVersion { producer, version })
    }
}

/// Returns `true` when `raw` satisfies the OKF v0.3 actor grammar (§7).
#[must_use]
pub fn is_valid_okf_actor(raw: &str) -> bool {
    parse_okf_actor(raw).is_some()
}

fn is_valid_actor_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'_')
        })
}

fn is_valid_producer_name(producer: &str) -> bool {
    let mut bytes = producer.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Parse an OKF v0.3 timestamp per `SPEC.md` §5 and §13.2.
///
/// Valid forms (RFC 3339 profile of ISO 8601):
/// - `date-time` with an explicit UTC offset (`Z`/`z` or `±HH:MM`), e.g. `"2026-06-30T14:00:00Z"`.
/// - `full-date` (`YYYY-MM-DD`), e.g. `"2026-06-30"`, meaning the start of that day in UTC
///   (`2026-06-30T00:00:00Z`).
///
/// Date-times lacking an explicit offset (e.g. `"2026-06-30T14:00:00"`) are rejected per §13.2.
#[must_use]
pub fn parse_okf_timestamp(raw: &str) -> Option<jiff::Timestamp> {
    if raw.len() < 10 || raw != raw.trim() {
        return None;
    }
    let bytes = raw.as_bytes();
    if !is_yyyy_mm_dd(&bytes[..10]) {
        return None;
    }
    if bytes.len() == 10 {
        let date = raw.parse::<jiff::civil::Date>().ok()?;
        return date
            .at(0, 0, 0, 0)
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .ok()
            .map(|z| z.timestamp());
    }
    // RFC 3339 `date-time` (allowing `T`, `t`, or space from YAML-native timestamps).
    if !matches!(bytes[10], b'T' | b't' | b' ') || bytes.len() < 20 {
        return None;
    }
    let time_and_offset = &bytes[11..];
    if time_and_offset.len() < 9 || !is_hh_mm_ss(&time_and_offset[..8]) {
        return None;
    }
    let mut pos = 8;
    if time_and_offset.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while time_and_offset.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        if pos == frac_start {
            return None;
        }
    }
    let offset = &time_and_offset[pos..];
    if !is_rfc3339_offset(offset) {
        return None;
    }
    raw.parse::<jiff::Timestamp>().ok()
}

/// Returns `true` when `raw` is a valid OKF v0.3 timestamp (`date-time` or `YYYY-MM-DD`).
#[must_use]
pub fn is_valid_okf_timestamp(raw: &str) -> bool {
    parse_okf_timestamp(raw).is_some()
}

fn is_yyyy_mm_dd(bytes: &[u8]) -> bool {
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

fn is_hh_mm_ss(bytes: &[u8]) -> bool {
    bytes.len() == 8
        && bytes[2] == b':'
        && bytes[5] == b':'
        && bytes[0..2].iter().all(u8::is_ascii_digit)
        && bytes[3..5].iter().all(u8::is_ascii_digit)
        && bytes[6..8].iter().all(u8::is_ascii_digit)
}

fn is_rfc3339_offset(offset: &[u8]) -> bool {
    match offset {
        [b'Z' | b'z'] => true,
        [b'+' | b'-', h1, h2, b':', m1, m2]
            if h1.is_ascii_digit()
                && h2.is_ascii_digit()
                && m1.is_ascii_digit()
                && m2.is_ascii_digit() =>
        {
            let hours = (h1 - b'0') * 10 + (h2 - b'0');
            let mins = (m1 - b'0') * 10 + (m2 - b'0');
            hours <= 23 && mins <= 59
        }
        _ => false,
    }
}

/// Derive a concept's dynamic OKF v0.3 trust tier from its frontmatter (`SPEC.md` §5.3, §7, §13.1).
///
/// Rules:
/// - `verified` may be either an array of `{ by, at }` objects or a single `{ by, at }`
///   mapping (§5.2, §11.2 rule 2). Entries missing a valid actor `by` or timestamp `at`
///   are ignored (§5.2, §11.2 rule 3).
/// - When `generated.at` is present, only verification events with `verified.at >= generated.at`
///   count as **current** (§5.3); if `generated.at` is present and non-empty but malformed,
///   no verification event is treated as current (fail-closed to [`OkfTrustTier::Unverified`]).
/// - Only an individual `human:<id>` current verifier grants [`OkfTrustTier::HumanReviewed`];
///   `team:<id>`, `process:<id>`, `<producer>/<version>`, and other valid schemes grant at
///   most [`OkfTrustTier::MachineConfirmed`].
#[must_use]
pub fn derive_trust_tier(frontmatter: &Value) -> OkfTrustTier {
    let generated_instant = match frontmatter.get("generated") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::Object(gen_map)) => match gen_map.get("at") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(Value::String(s)) => match parse_okf_timestamp(s) {
                Some(ts) => Some(ts),
                None => return OkfTrustTier::Unverified,
            },
            Some(_) => return OkfTrustTier::Unverified,
        },
        Some(_) => return OkfTrustTier::Unverified,
    };

    let single_buf;
    let events: &[Value] = match frontmatter.get("verified") {
        None | Some(Value::Null) => return OkfTrustTier::Unverified,
        Some(Value::String(s)) if s.is_empty() => return OkfTrustTier::Unverified,
        Some(Value::Array(items)) => items.as_slice(),
        Some(obj @ Value::Object(_)) => {
            single_buf = std::slice::from_ref(obj);
            single_buf
        }
        Some(_) => return OkfTrustTier::Unverified,
    };

    let mut machine_confirmed = false;
    for event in events {
        let Some(map) = event.as_object() else {
            continue;
        };
        let (Some(by_raw), Some(at_raw)) = (
            map.get("by").and_then(Value::as_str),
            map.get("at").and_then(Value::as_str),
        ) else {
            continue;
        };
        let (Some(actor), Some(verified_at)) =
            (parse_okf_actor(by_raw), parse_okf_timestamp(at_raw))
        else {
            continue;
        };
        if generated_instant.is_some_and(|gen_at| verified_at < gen_at) {
            continue;
        }
        if matches!(actor, OkfActor::Human(_)) {
            return OkfTrustTier::HumanReviewed;
        }
        machine_confirmed = true;
    }

    if machine_confirmed {
        OkfTrustTier::MachineConfirmed
    } else {
        OkfTrustTier::Unverified
    }
}

/// Resolve an in-bundle OKF path field or link target to a normalized bundle-root-relative
/// path (`SPEC.md` §6, §6.2, §12.1).
///
/// - Leading `/` resolves from the bundle root (`"/metrics/gross-margin.md"` → `"metrics/gross-margin.md"`).
/// - Under OKF v0.3 (`bundle_version` is `Some("0.3")` or `None`), any non-`/` path resolves
///   from the directory of `concept_path` (`"../computations/revenue.md"` from
///   `"metrics/revenue.md"` → `"computations/revenue.md"`).
/// - Under OKF v0.2 (`bundle_version` is `Some("0.2")` or `Some("0.1")`), explicit `./` and
///   `../` paths resolve from `concept_path`'s directory while bare paths without leading `/`,
///   `./`, or `../` resolve from the bundle root (§12.1 / §13.1 compatibility; see
///   [`resolve_okf_path_in_bundle`] when probing against an explicit set of bundle files).
/// - Rejects empty strings, surrounding whitespace, NUL/control characters, backslashes,
///   protocol-relative `//`, URI schemes (`https:...`), Windows drive prefixes (`C:...`, `/C:...`),
///   directory-trailing `/`, and any `..` traversal that escapes above the bundle root.
#[must_use]
pub fn resolve_okf_path(
    concept_path: &str,
    target_raw: &str,
    bundle_version: Option<&str>,
) -> Option<String> {
    let concept_dir = parse_concept_dir_segments(concept_path)?;
    let decoded = sanitize_and_decode_okf_target(target_raw)?;
    let is_legacy_v02 = matches!(bundle_version, Some("0.1" | "0.2"));
    let root_relative = decoded.starts_with('/')
        || (is_legacy_v02 && !decoded.starts_with("./") && !decoded.starts_with("../"));
    resolve_segments(
        if root_relative { &[] } else { &concept_dir },
        decoded.trim_start_matches('/'),
    )
}

/// Resolve an in-bundle OKF path field against a bundle membership predicate (`exists`),
/// implementing the exact two-step §6.2 + §12.1 lookup:
///
/// 1. Resolve from the bundle root if `target_raw` starts with `/`, otherwise from the
///    directory of `concept_path` (§6). If `exists(&candidate)` holds, return it.
/// 2. If `target_raw` had no leading `/` and `bundle_version` is `"0.2"`, `"0.1"`, or `None`
///    (§12.1), try resolving `target_raw` from the bundle root and return it if `exists` holds.
#[must_use]
pub fn resolve_okf_path_in_bundle<F>(
    concept_path: &str,
    target_raw: &str,
    bundle_version: Option<&str>,
    mut exists: F,
) -> Option<String>
where
    F: FnMut(&str) -> bool,
{
    let concept_dir = parse_concept_dir_segments(concept_path)?;
    let decoded = sanitize_and_decode_okf_target(target_raw)?;
    if decoded.starts_with('/') {
        let root_path = resolve_segments(&[], decoded.trim_start_matches('/'))?;
        return exists(&root_path).then_some(root_path);
    }
    let dir_path = resolve_segments(&concept_dir, &decoded)?;
    if exists(&dir_path) {
        return Some(dir_path);
    }
    if allows_v02_bundle_root_fallback(bundle_version) {
        let root_path = resolve_segments(&[], &decoded)?;
        if root_path != dir_path && exists(&root_path) {
            return Some(root_path);
        }
    }
    None
}

fn allows_v02_bundle_root_fallback(bundle_version: Option<&str>) -> bool {
    match bundle_version {
        None | Some("0.1" | "0.2") => true,
        Some(v) => v
            .split_once('.')
            .and_then(|(maj, min)| Some((maj.parse::<u32>().ok()?, min.parse::<u32>().ok()?)))
            .is_some_and(|(maj, min)| maj == 0 && min <= 2),
    }
}

fn parse_concept_dir_segments(concept_path: &str) -> Option<Vec<&str>> {
    if concept_path.is_empty()
        || concept_path != concept_path.trim()
        || concept_path.contains('\\')
        || concept_path.starts_with("//")
        || concept_path.chars().any(char::is_control)
        || has_windows_drive_prefix(concept_path.trim_start_matches('/'))
        || has_uri_scheme(concept_path)
    {
        return None;
    }
    let trimmed = concept_path.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.ends_with('/') {
        return None;
    }
    let mut normalized = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                normalized.pop()?;
            }
            seg => normalized.push(seg),
        }
    }
    if normalized.is_empty() {
        return None;
    }
    normalized.pop(); // drop filename, leaving parent directory segments
    Some(normalized)
}

fn sanitize_and_decode_okf_target(target_raw: &str) -> Option<String> {
    if target_raw.is_empty()
        || target_raw != target_raw.trim()
        || target_raw.contains('\\')
        || target_raw.starts_with("//")
        || target_raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        || has_windows_drive_prefix(target_raw.trim_start_matches('/'))
        || has_uri_scheme(target_raw)
    {
        return None;
    }
    let without_fragment = target_raw.split_once('#').map_or(target_raw, |(p, _)| p);
    if without_fragment.is_empty() || without_fragment.ends_with('/') {
        return None;
    }
    let decoded = percent_decode_once(without_fragment)?;
    if decoded.is_empty()
        || decoded.contains('\\')
        || decoded.starts_with("//")
        || decoded.ends_with('/')
        || decoded.chars().any(char::is_control)
        || has_windows_drive_prefix(decoded.trim_start_matches('/'))
        || has_uri_scheme(&decoded)
    {
        return None;
    }
    Some(decoded)
}

fn resolve_segments(base_dir: &[&str], rel: &str) -> Option<String> {
    let mut stack: Vec<&str> = base_dir.to_vec();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            seg => {
                if has_windows_drive_prefix(seg) {
                    return None;
                }
                stack.push(seg);
            }
        }
    }
    if stack.is_empty() {
        None
    } else {
        Some(stack.join("/"))
    }
}

fn percent_decode_once(input: &str) -> Option<String> {
    if !input.contains('%') {
        return Some(input.to_string());
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex_nibble),
                bytes.get(i + 2).copied().and_then(hex_nibble),
            )
        {
            let byte = (hi << 4) | lo;
            if byte.is_ascii_control() {
                return None;
            }
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// True when `s` starts with an RFC 3986 URI scheme of length >= 2 (e.g. `https:`, `ai-memory:`).
/// Single-letter `C:` prefixes are handled separately by [`has_windows_drive_prefix`].
fn has_uri_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    if scheme.len() < 2 || scheme.contains('/') {
        return false;
    }
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Return the raw `superseded_by` value from frontmatter, when present as a string.
#[must_use]
pub fn superseded_by(frontmatter: &Value) -> Option<&str> {
    frontmatter.get("superseded_by")?.as_str()
}

/// Validate `superseded_by` on `concept_path` per OKF v0.3 §5.4 and §6.2.
///
/// When `value` is `Value::Null`, returns `Ok(None)`. Otherwise requires a non-empty
/// in-bundle relative path (either `/`-prefixed or concept-directory-relative) that
/// resolves inside the bundle root without `..` escape, NUL/control bytes, or drive prefixes.
///
/// # Errors
/// Returns a human-readable validation error if `value` is malformed or escapes the bundle root.
pub fn validate_superseded_by(concept_path: &str, value: &Value) -> Result<Option<String>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(raw) => resolve_okf_path(concept_path, raw, Some(OKF_VERSION))
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "`superseded_by` value {raw:?} on {concept_path} is not a valid in-bundle OKF path"
                )
            }),
        _ => Err(format!(
            "`superseded_by` on {concept_path} must be a relative path string"
        )),
    }
}

fn validate_path_or_uri_field(
    concept_path: &str,
    field_name: &str,
    value: &Value,
    bundle_version: Option<&str>,
    allow_scope_descriptor: bool,
) -> Result<(), String> {
    match value {
        Value::Null => Ok(()),
        Value::String(raw) if raw.is_empty() => Ok(()),
        Value::String(raw) => {
            if raw != raw.trim()
                || raw.chars().any(char::is_control)
                || raw.contains('\\')
                || has_windows_drive_prefix(raw.trim_start_matches('/'))
            {
                return Err(format!(
                    "`{field_name}` on {concept_path} contains an invalid or unsafe path: {raw:?}"
                ));
            }
            if has_uri_scheme(raw) && !raw.chars().any(char::is_whitespace) {
                return Ok(());
            }
            if allow_scope_descriptor && raw.contains(' ') {
                // §5.1 scope descriptor (e.g. "all queries in BigQuery project X"):
                // still reject `..` traversal tokens disguised with spaces.
                if raw.split('/').any(|seg| seg.trim() == "..") {
                    return Err(format!(
                        "`{field_name}` on {concept_path} cannot traverse `..`: {raw:?}"
                    ));
                }
                return Ok(());
            }
            resolve_okf_path(concept_path, raw, bundle_version)
                .map(|_| ())
                .ok_or_else(|| {
                    format!(
                        "`{field_name}` on {concept_path} is not a valid URI or in-bundle OKF path: {raw:?}"
                    )
                })
        }
        _ => Err(format!("`{field_name}` on {concept_path} must be a string")),
    }
}

fn validate_optional_timestamp_field(
    concept_path: &str,
    field_name: &str,
    value: &Value,
) -> Result<(), String> {
    match value {
        Value::Null => Ok(()),
        Value::String(raw) if raw.is_empty() => Ok(()),
        Value::String(raw) if is_valid_okf_timestamp(raw) => Ok(()),
        Value::String(raw) => Err(format!(
            "`{field_name}` on {concept_path} is not a valid OKF RFC 3339 date-time or YYYY-MM-DD date: {raw:?}"
        )),
        _ => Err(format!(
            "`{field_name}` on {concept_path} must be an RFC 3339 timestamp string"
        )),
    }
}

fn validate_optional_actor_field(
    concept_path: &str,
    field_name: &str,
    value: &Value,
) -> Result<(), String> {
    match value {
        Value::Null => Ok(()),
        Value::String(raw) if raw.is_empty() => Ok(()),
        Value::String(raw) if is_valid_okf_actor(raw) => Ok(()),
        Value::String(raw) => Err(format!(
            "`{field_name}` on {concept_path} is not a valid OKF actor (`<scheme>:<id>` or `<producer>/<version>`): {raw:?}"
        )),
        _ => Err(format!(
            "`{field_name}` on {concept_path} must be an actor string"
        )),
    }
}

fn validate_usage_window(
    concept_path: &str,
    field_name: &str,
    value: &Value,
) -> Result<(), String> {
    match value {
        Value::Null => Ok(()),
        Value::String(s) if s.is_empty() => Ok(()),
        Value::Object(map) => {
            if let Some(from) = map.get("from") {
                validate_optional_timestamp_field(
                    concept_path,
                    &format!("{field_name}.from"),
                    from,
                )?;
            }
            if let Some(to) = map.get("to") {
                validate_optional_timestamp_field(concept_path, &format!("{field_name}.to"), to)?;
            }
            Ok(())
        }
        _ => Err(format!(
            "`{field_name}` on {concept_path} must be a `{{ from, to }}` mapping"
        )),
    }
}

/// Validate one OKF concept document's frontmatter (`SPEC.md` §4, §5, §6.2, §7, §10.2, §11).
///
/// Checks required `type`, timestamp fields (accepting both RFC 3339 `date-time` and bare
/// `YYYY-MM-DD` dates per §5 / §13.2), actor fields (including `team:<id>` per §7),
/// `superseded_by` (§5.4), and all §6.2 path/URI fields (`resource`, `sources[].resource`,
/// `computation`, `executor.resource`, `attester.resource`), while tolerating unknown
/// extension keys at every level (§4.1).
///
/// # Errors
/// Returns an error string naming the offending field and concept path on violation.
pub fn validate_concept_frontmatter(
    concept_path: &str,
    frontmatter: &Value,
    bundle_version: Option<&str>,
) -> Result<(), String> {
    let Some(map) = frontmatter.as_object() else {
        return Err(format!(
            "frontmatter on {concept_path} must be a YAML mapping"
        ));
    };
    if !is_conformant(frontmatter) {
        return Err(format!(
            "concept {concept_path} is missing a non-empty `type`"
        ));
    }

    if let Some(val) = map.get("superseded_by") {
        validate_superseded_by(concept_path, val)?;
    }
    if let Some(val) = map.get("stale_after") {
        validate_optional_timestamp_field(concept_path, "stale_after", val)?;
    }
    if let Some(val) = map.get("resource") {
        validate_path_or_uri_field(concept_path, "resource", val, bundle_version, false)?;
    }
    if let Some(val) = map.get("computation") {
        validate_path_or_uri_field(concept_path, "computation", val, bundle_version, false)?;
    }
    if let Some(Value::Object(exec)) = map.get("executor")
        && let Some(res) = exec.get("resource")
    {
        validate_path_or_uri_field(
            concept_path,
            "executor.resource",
            res,
            bundle_version,
            false,
        )?;
    }
    if let Some(Value::Object(att)) = map.get("attester")
        && let Some(res) = att.get("resource")
    {
        validate_path_or_uri_field(
            concept_path,
            "attester.resource",
            res,
            bundle_version,
            false,
        )?;
    }

    if let Some(gen_val) = map.get("generated") {
        match gen_val {
            Value::Null => {}
            Value::String(s) if s.is_empty() => {}
            Value::Object(gen_map) => {
                if let Some(by) = gen_map.get("by") {
                    validate_optional_actor_field(concept_path, "generated.by", by)?;
                }
                if let Some(at) = gen_map.get("at") {
                    validate_optional_timestamp_field(concept_path, "generated.at", at)?;
                }
            }
            _ => {
                return Err(format!("`generated` on {concept_path} must be a mapping"));
            }
        }
    }

    if let Some(ver_val) = map.get("verified") {
        let single_buf;
        let items: Option<&[Value]> = match ver_val {
            Value::Null => None,
            Value::String(s) if s.is_empty() => None,
            Value::Array(arr) => Some(arr.as_slice()),
            obj @ Value::Object(_) => {
                single_buf = std::slice::from_ref(obj);
                Some(single_buf)
            }
            _ => {
                return Err(format!(
                    "`verified` on {concept_path} must be a mapping or list of mappings"
                ));
            }
        };
        if let Some(items) = items {
            for (idx, item) in items.iter().enumerate() {
                let Some(ev) = item.as_object() else {
                    return Err(format!(
                        "`verified[{idx}]` on {concept_path} must be a `{{ by, at }}` mapping"
                    ));
                };
                if let Some(by) = ev.get("by") {
                    validate_optional_actor_field(
                        concept_path,
                        &format!("verified[{idx}].by"),
                        by,
                    )?;
                }
                if let Some(at) = ev.get("at") {
                    validate_optional_timestamp_field(
                        concept_path,
                        &format!("verified[{idx}].at"),
                        at,
                    )?;
                }
            }
        }
    }

    if let Some(src_val) = map.get("sources") {
        let single_buf;
        let items: Option<&[Value]> = match src_val {
            Value::Null => None,
            Value::String(s) if s.is_empty() => None,
            Value::Array(arr) => Some(arr.as_slice()),
            obj @ Value::Object(_) => {
                single_buf = std::slice::from_ref(obj);
                Some(single_buf)
            }
            _ => {
                return Err(format!(
                    "`sources` on {concept_path} must be a mapping or list of mappings"
                ));
            }
        };
        if let Some(items) = items {
            for (idx, item) in items.iter().enumerate() {
                let Some(entry) = item.as_object() else {
                    return Err(format!(
                        "`sources[{idx}]` on {concept_path} must be a mapping"
                    ));
                };
                if let Some(res) = entry.get("resource") {
                    validate_path_or_uri_field(
                        concept_path,
                        &format!("sources[{idx}].resource"),
                        res,
                        bundle_version,
                        true,
                    )?;
                }
                if let Some(author) = entry.get("author") {
                    validate_optional_actor_field(
                        concept_path,
                        &format!("sources[{idx}].author"),
                        author,
                    )?;
                }
                if let Some(lm) = entry.get("last_modified") {
                    validate_optional_timestamp_field(
                        concept_path,
                        &format!("sources[{idx}].last_modified"),
                        lm,
                    )?;
                }
                if let Some(win) = entry.get("usage_window") {
                    validate_usage_window(
                        concept_path,
                        &format!("sources[{idx}].usage_window"),
                        win,
                    )?;
                }
            }
        }
    }

    if let Some(win) = map.get("usage_window") {
        validate_usage_window(concept_path, "usage_window", win)?;
    }

    Ok(())
}

/// Validate the YAML frontmatter of a bundle-root `index.md` (`SPEC.md` §8.1, §13.3).
///
/// Accepts:
/// - `Value::Null` (a frontmatter-less `index.md` is valid per §8.1).
/// - A mapping with optional `okf_version` (`"0.2"` or `"0.3"`), optional string `title`,
///   `description`, and `license` (SPDX expression or non-escaping in-bundle path), plus
///   optional `x-*` extension keys (§4.1, §13.3).
///
/// Returns the declared `okf_version` when present.
///
/// # Errors
/// Returns an error string when `index.md` carries a concept `type`, an unsupported or
/// unquoted `okf_version`, an escaping `license` path, or disallowed frontmatter keys/shapes.
pub fn validate_root_index_frontmatter(frontmatter: &Value) -> Result<Option<String>, String> {
    let map = match frontmatter {
        Value::Null => return Ok(None),
        Value::Object(map) => map,
        _ => return Err("bundle-root `index.md` frontmatter must be a YAML mapping".into()),
    };

    if map
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.trim().is_empty())
    {
        return Err(
            "bundle-root `index.md` is reserved by OKF §3.1 and cannot carry concept `type`".into(),
        );
    }

    let mut version = None;
    for (key, val) in map {
        match key.as_str() {
            "okf_version" => match val {
                Value::Null => {}
                Value::String(s) if s.is_empty() => {}
                Value::String(s) if is_supported_okf_version(s) => {
                    version = Some(s.clone());
                }
                Value::String(s) => {
                    return Err(format!(
                        "unsupported `okf_version` {s:?} in root `index.md` (expected one of {SUPPORTED_OKF_VERSIONS:?})"
                    ));
                }
                _ => {
                    return Err(
                        "`okf_version` in root `index.md` must be a quoted string (e.g. \"0.3\")"
                            .into(),
                    );
                }
            },
            "title" | "description" => {
                if !matches!(val, Value::Null | Value::String(_)) {
                    return Err(format!(
                        "`{key}` in root `index.md` frontmatter must be a string"
                    ));
                }
            }
            "license" => match val {
                Value::Null => {}
                Value::String(s) => validate_index_license(s)?,
                _ => {
                    return Err("`license` in root `index.md` frontmatter must be a string".into());
                }
            },
            ext if ext.starts_with("x-") && ext.len() > 2 => {}
            other => {
                return Err(format!(
                    "unexpected key {other:?} in root `index.md` frontmatter (OKF §8.1 permits `okf_version`, `title`, `description`, `license`, and `x-*` extensions)"
                ));
            }
        }
    }

    Ok(version)
}

fn validate_index_license(raw: &str) -> Result<(), String> {
    if raw.chars().any(char::is_control)
        || raw.contains('\\')
        || has_windows_drive_prefix(raw.trim_start_matches('/'))
    {
        return Err(format!(
            "`license` in root `index.md` contains invalid characters or drive prefix: {raw:?}"
        ));
    }
    if raw.split('/').any(|seg| seg.trim() == "..") {
        // An in-bundle path cannot escape above the bundle root (`index.md` sits at depth 0).
        if resolve_okf_path("index.md", raw, Some(OKF_VERSION)).is_none() {
            return Err(format!(
                "`license` path in root `index.md` escapes the bundle root: {raw:?}"
            ));
        }
    }
    Ok(())
}

/// Build the frontmatter entries for a regenerated bundle-root `index.md` (`SPEC.md` §8.1).
///
/// Stamps `okf_version: "0.3"` and preserves `title`, `description`, `license`, and any
/// `x-*` extension keys from an existing root `index.md` in canonical order so regenerating
/// `index.md` never drops bundle-level metadata.
#[must_use]
pub fn build_root_index_frontmatter_entries(existing: Option<&Value>) -> Vec<(String, Value)> {
    let mut entries = vec![("okf_version".to_string(), Value::String(OKF_VERSION.into()))];
    let Some(map) = existing.and_then(Value::as_object) else {
        return entries;
    };
    for key in ["title", "description", "license"] {
        if let Some(val @ Value::String(s)) = map.get(key)
            && !s.is_empty()
        {
            entries.push((key.to_string(), val.clone()));
        }
    }
    let mut extensions: Vec<(&String, &Value)> = map
        .iter()
        .filter(|(k, v)| k.starts_with("x-") && k.len() > 2 && !v.is_null())
        .collect();
    extensions.sort_by_key(|(k, _)| k.as_str());
    for (k, v) in extensions {
        entries.push((k.clone(), v.clone()));
    }
    entries
}

/// Classify and validate any `.md` file inside an OKF bundle (`SPEC.md` §3.1, §3.2, §8, §9, §11.1).
///
/// - Root `index.md`: validated by [`validate_root_index_frontmatter`].
/// - Subdirectory `index.md`: must have no frontmatter (§8).
/// - `log.md` (at any depth): must have no frontmatter (§9).
/// - Non-reserved `.md` with non-empty `type`: validated by [`validate_concept_frontmatter`].
/// - Non-reserved `.md` without `type` (e.g. `README.md`, `log-YYYY-MM.md`): frontmatter must
///   be absent (`Null`) or a YAML mapping (`Object`); returns [`OkfMarkdownKind::NonConceptDoc`]
///   without false conformance errors (§3.2 rule 2, §11.1).
///
/// # Errors
/// Returns an error string when a reserved file violates §8/§9 or a concept/frontmatter block
/// fails OKF conformance.
pub fn classify_and_validate_okf_markdown(
    rel_path: &str,
    frontmatter: &Value,
    bundle_version: Option<&str>,
) -> Result<OkfMarkdownKind, String> {
    let rel = rel_path.trim_start_matches('/');
    let basename = rel.rsplit_once('/').map_or(rel, |(_, name)| name);
    let is_empty_fm = frontmatter.is_null() || frontmatter.as_object().is_some_and(Map::is_empty);

    if rel == "index.md" {
        validate_root_index_frontmatter(frontmatter)?;
        return Ok(OkfMarkdownKind::RootIndex);
    }
    if basename == "index.md" {
        if !is_empty_fm {
            return Err(format!(
                "subdirectory index {rel} must not carry frontmatter (OKF v0.3 §3.1 / §8)"
            ));
        }
        return Ok(OkfMarkdownKind::SubdirIndex);
    }
    if basename == "log.md" {
        if !is_empty_fm {
            return Err(format!(
                "log file {rel} must not carry frontmatter (OKF v0.3 §3.1 / §9)"
            ));
        }
        return Ok(OkfMarkdownKind::Log);
    }
    if is_conformant(frontmatter) {
        validate_concept_frontmatter(rel, frontmatter, bundle_version)?;
        return Ok(OkfMarkdownKind::Concept);
    }
    if !frontmatter.is_null() && !frontmatter.is_object() {
        return Err(format!(
            "frontmatter on {rel} must parse as a YAML mapping (OKF v0.3 §4 / §11.1)"
        ));
    }
    Ok(OkfMarkdownKind::NonConceptDoc)
}

/// `generated.by` for pages produced by ai-memory itself (the zero-LLM
/// consolidator, scaffolding, sweeps) — the spec's `process:<id>` actor
/// form, versioned so a bundle records which build wrote what.
#[must_use]
pub fn process_actor() -> String {
    format!("process:ai-memory/{}", env!("CARGO_PKG_VERSION"))
}

/// Derive the required OKF `type` from the page's path family, with an
/// explicit `kind`/`slot_kind` frontmatter value taking precedence over
/// the path default.
///
/// Keep the path-family default table synchronized with
/// `companions/ai-memory-wikisync/src/bidi.rs::imported_okf_type` (enforced by
/// `repo_layout::wikisync_imported_okf_types_match_core_derive_type`).
#[must_use]
pub fn derive_type(path: &str, frontmatter: &Value) -> String {
    if let Some(kind) = frontmatter.get("kind").and_then(Value::as_str) {
        match kind {
            "fact" => return "Fact".into(),
            "note" => return "Note".into(),
            "procedure" => return "Procedure".into(),
            "decision" => return "Decision".into(),
            _ => {}
        }
    }
    if let Some(slot) = frontmatter.get("slot_kind").and_then(Value::as_str) {
        match slot {
            "invariant" => return "Invariant".into(),
            "state" => return "State".into(),
            _ => {}
        }
    }
    let family = path.split('/').next().unwrap_or("");
    match family {
        "sessions" => "Session Summary",
        "_rules" => "Rule",
        "gotchas" => "Gotcha",
        "decisions" => "Decision",
        "procedures" => "Procedure",
        "concepts" => "Concept",
        "notes" => "Note",
        "runbooks" => "Runbook",
        "_slots" => "State",
        "_lint" => "Lint Report",
        "_pending" => "Pending Note",
        _ => "Note",
    }
    .into()
}

/// Fill the deterministic OKF keys into `frontmatter`, touching nothing
/// already present and inventing nothing non-derivable. Idempotent:
/// conforming conformed frontmatter is a no-op.
pub fn conform_frontmatter(path: &str, frontmatter: &mut Value) {
    if !frontmatter.is_object() {
        *frontmatter = Value::Object(Map::new());
    }
    let derived_type = derive_type(path, frontmatter);
    let map = frontmatter.as_object_mut().expect("object ensured above");

    if map
        .get("type")
        .and_then(Value::as_str)
        .is_none_or(|t| t.trim().is_empty())
    {
        map.insert("type".into(), Value::String(derived_type));
    }

    // description ← existing summary (recommended key; only when we
    // actually have one).
    if !map.contains_key("description")
        && let Some(summary) = map.get("summary").and_then(Value::as_str)
        && !summary.trim().is_empty()
    {
        map.insert("description".into(), Value::String(summary.to_string()));
    }

    if map.contains_key("stale_after") {
        repair_date_only_stale_after_in(map);
    } else if let Some(stale) = map
        .get("expires_at")
        .and_then(Value::as_str)
        .and_then(stale_after_for_expiry)
    {
        map.insert("stale_after".into(), Value::String(stale.into_owned()));
    }

    // sources ← session provenance already stamped by the consolidator.
    if !map.contains_key("sources")
        && let Some(session) = map.get("session_id").and_then(Value::as_str)
    {
        let mut entry = Map::new();
        entry.insert(
            "resource".into(),
            Value::String(format!("ai-memory://session/{session}")),
        );
        if let Some(agent) = map.get("agent").and_then(Value::as_str) {
            // The OKF actor grammar (§7) requires `<producer>/<version>`
            // for agents or `<scheme>:<id>` (`process:<id>`, `team:<id>`,
            // `human:<id>`); a bare `claude-code` matches neither. We don't
            // track a per-harness semantic version, so `process:<id>` is the
            // accurate, non-fabricated choice.
            entry.insert("author".into(), Value::String(format!("process:{agent}")));
        }
        map.insert("sources".into(), Value::Array(vec![Value::Object(entry)]));
    }

    // generated.by — the actor that produced the content. LLM-written
    // pages carry a model identity in `generated_by_model` (when the
    // consolidator knows it); everything else is this process.
    let by = map
        .get("generated_by_model")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(process_actor);
    match map.get_mut("generated") {
        Some(Value::Object(generated)) => {
            generated
                .entry("by".to_string())
                .or_insert(Value::String(by));
        }
        _ => {
            map.insert("generated".into(), json!({ "by": by }));
        }
    }
}

/// Preserve the original spelling when OKF reads the same instant as the TTL.
/// OKF reads a bare date as midnight, while a TTL ends that day. Jiff also
/// accepts forms outside the OKF grammar, including offsets without a colon.
#[must_use]
pub fn stale_after_for_expiry(raw: &str) -> Option<std::borrow::Cow<'_, str>> {
    let instant = crate::page::parse_expires_at_instant(raw)?;
    if parse_okf_timestamp(raw) == Some(instant) {
        Some(raw.into())
    } else {
        Some(instant.to_string().into())
    }
}

/// Older builds copied bare dates and some non-RFC 3339 timestamps from
/// `expires_at`. Repair only exact copies. An independently authored
/// `stale_after`, including a bare date in an imported concept, stays as is.
pub fn repair_date_only_stale_after(frontmatter: &mut Value) -> bool {
    frontmatter
        .as_object_mut()
        .is_some_and(repair_date_only_stale_after_in)
}

fn repair_date_only_stale_after_in(map: &mut Map<String, Value>) -> bool {
    let (Some(Value::String(stale)), Some(Value::String(expires))) =
        (map.get("stale_after"), map.get("expires_at"))
    else {
        return false;
    };
    if stale != expires {
        return false;
    }
    let Some(derived) =
        stale_after_for_expiry(expires).filter(|value| value.as_ref() != stale.as_str())
    else {
        return false;
    };
    map.insert("stale_after".into(), Value::String(derived.into_owned()));
    true
}

/// Clone `frontmatter` with `generated.at` removed — the store compares
/// idempotency on this projection so an unchanged page never supersedes
/// itself over a timestamp.
#[must_use]
pub fn strip_generated_at(frontmatter: &Value) -> Value {
    let mut out = frontmatter.clone();
    if let Some(generated) = out.get_mut("generated").and_then(Value::as_object_mut) {
        generated.remove("at");
    }
    out
}

/// Stamp `generated.at` (ISO-8601, UTC seconds) onto conformed
/// frontmatter. Called only when the store decided content changed.
pub fn stamp_generated_at(frontmatter: &mut Value, at_iso8601: &str) {
    if let Some(generated) = frontmatter
        .get_mut("generated")
        .and_then(Value::as_object_mut)
    {
        generated.insert("at".into(), Value::String(at_iso8601.to_string()));
    }
}

/// The `generated.at` value, when present.
#[must_use]
pub fn generated_at(frontmatter: &Value) -> Option<&str> {
    frontmatter.get("generated")?.get("at")?.as_str()
}

/// A file-level concept presence/conformance verdict for one page's frontmatter:
/// non-empty `type` (`SPEC.md` §4.1: "`type` is the only key that is always required").
#[must_use]
pub fn is_conformant(frontmatter: &Value) -> bool {
    frontmatter
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn okf_version_targets_0_3_and_accepts_0_2_bundles() {
        assert_eq!(OKF_VERSION, "0.3");
        assert!(is_supported_okf_version("0.3"));
        assert!(is_supported_okf_version("0.2"));
        assert!(!is_supported_okf_version("0.1"));
        assert!(!is_supported_okf_version("1.0"));
        assert!(!is_supported_okf_version(""));
    }

    #[test]
    fn path_families_map_to_types() {
        for (path, expected) in [
            ("sessions/0192.md", "Session Summary"),
            ("_rules/deploy.md", "Rule"),
            ("gotchas/build.md", "Gotcha"),
            ("decisions/arch.md", "Decision"),
            ("procedures/release.md", "Procedure"),
            ("concepts/writer.md", "Concept"),
            ("notes/misc.md", "Note"),
            ("runbooks/oncall.md", "Runbook"),
            ("_lint/report.md", "Lint Report"),
            ("_pending/queue.md", "Pending Note"),
            ("unknown/where.md", "Note"),
        ] {
            assert_eq!(derive_type(path, &json!({})), expected, "{path}");
        }
    }

    #[test]
    fn kind_and_slot_kind_win_over_the_path_default() {
        assert_eq!(derive_type("notes/x.md", &json!({"kind": "fact"})), "Fact");
        assert_eq!(
            derive_type("_slots/current.md", &json!({"slot_kind": "invariant"})),
            "Invariant"
        );
        assert_eq!(
            derive_type("_slots/current.md", &json!({"slot_kind": "state"})),
            "State"
        );
    }

    #[test]
    fn conform_is_idempotent_and_preserves_existing_keys() {
        let mut fm = json!({
            "title": "T",
            "tier": "episodic",
            "session_id": "0192aaaa-0000-7000-8000-000000000000",
            "agent": "claude-code",
            "summary": "what happened",
            "expires_at": "2027-01-01T00:00:00Z",
        });
        conform_frontmatter("sessions/0192.md", &mut fm);
        let once = fm.clone();
        conform_frontmatter("sessions/0192.md", &mut fm);
        assert_eq!(once, fm, "second conform changed bytes");

        assert_eq!(fm["type"], "Session Summary");
        assert_eq!(fm["description"], "what happened");
        assert_eq!(fm["stale_after"], "2027-01-01T00:00:00Z");
        assert_eq!(
            fm["sources"][0]["resource"],
            "ai-memory://session/0192aaaa-0000-7000-8000-000000000000"
        );
        assert_eq!(fm["sources"][0]["author"], "process:claude-code");
        assert!(
            fm["generated"]["by"]
                .as_str()
                .unwrap()
                .starts_with("process:ai-memory/")
        );
        // extensions untouched
        assert_eq!(fm["tier"], "episodic");
    }

    #[test]
    fn a_date_only_ttl_becomes_an_offset_bearing_stale_after() {
        let mut fm = json!({"expires_at": "2026-10-01"});
        conform_frontmatter("notes/x.md", &mut fm);
        let once = fm.clone();
        conform_frontmatter("notes/x.md", &mut fm);
        assert_eq!(once, fm, "second conform changed bytes");
        // The TTL's own reading of a bare date: the end of that day, UTC.
        assert_eq!(fm["stale_after"], "2026-10-01T23:59:59.999999Z");
        assert_eq!(fm["expires_at"], "2026-10-01");
    }

    #[test]
    fn an_rfc3339_ttl_is_carried_into_stale_after_verbatim() {
        let mut fm = json!({"expires_at": "2026-10-01T12:00:00-03:00"});
        conform_frontmatter("notes/x.md", &mut fm);
        assert_eq!(fm["stale_after"], "2026-10-01T12:00:00-03:00");
    }

    #[test]
    fn derived_stale_after_is_exportable_for_other_accepted_time_formats() {
        for raw in [
            "2099-06-10T15:30Z",
            "2099-06-10T12:30:00-0300",
            " 2099-06-10T15:30:00Z ",
        ] {
            let mut fm = json!({"expires_at": raw});
            conform_frontmatter("notes/x.md", &mut fm);
            assert_eq!(fm["expires_at"], raw);
            assert_eq!(fm["stale_after"], "2099-06-10T15:30:00Z");
            validate_concept_frontmatter("notes/x.md", &fm, Some(OKF_VERSION)).unwrap();
            let mut old = json!({"expires_at": raw, "stale_after": raw});
            assert!(repair_date_only_stale_after(&mut old));
            assert_eq!(old["stale_after"], fm["stale_after"]);
            assert!(!repair_date_only_stale_after(&mut old));
        }
    }

    #[test]
    fn an_unparseable_ttl_derives_no_stale_after() {
        let mut fm = json!({"expires_at": "soon"});
        conform_frontmatter("notes/x.md", &mut fm);
        assert!(fm.get("stale_after").is_none());
    }

    #[test]
    fn a_stale_after_copied_from_a_date_only_ttl_is_repaired() {
        let mut fm = json!({"expires_at": "2026-10-01", "stale_after": "2026-10-01"});
        assert!(repair_date_only_stale_after(&mut fm));
        assert_eq!(fm["stale_after"], "2026-10-01T23:59:59.999999Z");
        assert!(
            !repair_date_only_stale_after(&mut fm),
            "repair is idempotent"
        );

        // conform_frontmatter repairs it too, so any rewrite heals the page.
        let mut old = json!({"expires_at": "2026-10-01", "stale_after": "2026-10-01"});
        conform_frontmatter("notes/x.md", &mut old);
        assert_eq!(old["stale_after"], "2026-10-01T23:59:59.999999Z");
    }

    #[test]
    fn a_stale_after_that_is_not_the_verbatim_copy_is_left_alone() {
        for mut fm in [
            json!({"expires_at": "2026-10-01", "stale_after": "2026-09-01"}),
            json!({"expires_at": "2026-10-01T12:00:00Z", "stale_after": "2026-10-01T12:00:00Z"}),
            json!({"stale_after": "2026-10-01"}),
        ] {
            let before = fm.clone();
            assert!(!repair_date_only_stale_after(&mut fm));
            assert_eq!(fm, before);
        }
    }

    #[test]
    fn bare_yyyy_mm_dd_dates_are_valid_v0_3_timestamps_at_utc_start_of_day() {
        let ts = parse_okf_timestamp("2026-06-30").expect("bare date valid in OKF v0.3");
        assert_eq!(ts.to_string(), "2026-06-30T00:00:00Z");

        assert!(is_valid_okf_timestamp("2026-06-30T14:00:00Z"));
        assert!(is_valid_okf_timestamp("2026-06-30T14:00:00-03:00"));
        assert!(is_valid_okf_timestamp("2026-06-30 14:00:00Z"));
        assert!(is_valid_okf_timestamp("2028-02-29")); // leap year

        // §13.2: date-time without an explicit offset stays invalid.
        assert!(!is_valid_okf_timestamp("2026-06-30T14:00:00"));
        assert!(!is_valid_okf_timestamp("2026-02-29")); // non-leap year
        assert!(!is_valid_okf_timestamp("2026-6-30"));
        assert!(!is_valid_okf_timestamp("2026-06-30T14:00:00+25:00"));
        assert!(!is_valid_okf_timestamp(" 2026-06-30"));
        assert!(!is_valid_okf_timestamp("soon"));

        // Imported/hand-edited concept carrying bare YYYY-MM-DD across all timestamp
        // families conforms without rewriting any of those dates.
        let mut imported = json!({
            "type": "Metric",
            "generated": { "by": "human:ahormati", "at": "2026-06-20" },
            "verified": [{ "by": "team:finance-fpa", "at": "2026-06-25" }],
            "stale_after": "2026-12-31",
            "sources": [{
                "resource": "https://wiki.acme/finance/rev",
                "author": "team:finance-fpa",
                "last_modified": "2026-06-18",
            }],
            "usage_window": { "from": "2026-06-01", "to": "2026-06-30" },
        });
        let snapshot = imported.clone();
        conform_frontmatter("metrics/revenue.md", &mut imported);
        assert_eq!(imported, snapshot, "bare v0.3 dates must not be rewritten");
        validate_concept_frontmatter("metrics/revenue.md", &imported, Some("0.3"))
            .expect("bare YYYY-MM-DD timestamps pass OKF v0.3 conformance");
    }

    #[test]
    fn actor_grammar_accepts_human_team_process_and_producer_version() {
        assert_eq!(
            parse_okf_actor("human:ahormati"),
            Some(OkfActor::Human("ahormati"))
        );
        assert_eq!(
            parse_okf_actor("team:finance-fpa"),
            Some(OkfActor::Team("finance-fpa"))
        );
        assert_eq!(
            parse_okf_actor("process:finance-nightly"),
            Some(OkfActor::Process("finance-nightly"))
        );
        assert_eq!(
            parse_okf_actor("process:ai-memory/3.7.0"),
            Some(OkfActor::Process("ai-memory/3.7.0"))
        );
        assert_eq!(
            parse_okf_actor("reference_agent/gemini-2.5-pro"),
            Some(OkfActor::ProducerVersion {
                producer: "reference_agent",
                version: "gemini-2.5-pro",
            })
        );
        assert_eq!(
            parse_okf_actor("openai-compat/qwen3:32b"),
            Some(OkfActor::ProducerVersion {
                producer: "openai-compat",
                version: "qwen3:32b",
            })
        );
        assert_eq!(
            parse_okf_actor("bot:ci-check"),
            Some(OkfActor::OtherScheme {
                scheme: "bot",
                id: "ci-check",
            })
        );

        for invalid in [
            "",
            "claude-code",
            "human:",
            "team:",
            "process:",
            ":ahormati",
            "agent/",
            "/1.0",
            "https://example.com/actor",
            "HUMAN:alice",
            "team:finance fpa",
            "human:a\nb",
        ] {
            assert!(
                !is_valid_okf_actor(invalid),
                "expected {invalid:?} to fail actor validation"
            );
        }
    }

    #[test]
    fn derive_trust_tier_enforces_currency_and_actor_ceiling() {
        // Unverified when verified is absent or empty.
        assert_eq!(
            derive_trust_tier(&json!({"type": "Note"})),
            OkfTrustTier::Unverified
        );
        assert_eq!(OkfTrustTier::Unverified.as_str(), "unverified");
        assert_eq!(OkfTrustTier::MachineConfirmed.as_str(), "machine-confirmed");
        assert_eq!(OkfTrustTier::HumanReviewed.as_str(), "human-reviewed");

        // Current human review (`verified.at >= generated.at`) -> HumanReviewed.
        let human_current = json!({
            "type": "Metric",
            "generated": { "by": "reference_agent/gemini-2.5-pro", "at": "2026-06-20T14:00:00Z" },
            "verified": { "by": "human:ahormati", "at": "2026-06-25T09:00:00Z" },
        });
        assert_eq!(
            derive_trust_tier(&human_current),
            OkfTrustTier::HumanReviewed
        );

        // Equal instant (`verified.at == generated.at`) is current per §5.3.
        let equal_instant = json!({
            "type": "Metric",
            "generated": { "by": "human:ahormati", "at": "2026-06-25T09:00:00Z" },
            "verified": [{ "by": "human:ahormati", "at": "2026-06-25T09:00:00Z" }],
        });
        assert_eq!(
            derive_trust_tier(&equal_instant),
            OkfTrustTier::HumanReviewed
        );

        // Editing the page (`generated.at` advancing past `verified.at`) drops trust to Unverified!
        let edited_after_review = json!({
            "type": "Metric",
            "generated": { "by": "reference_agent/gemini-2.5-pro", "at": "2026-06-26T00:00:01Z" },
            "verified": [{ "by": "human:ahormati", "at": "2026-06-25T09:00:00Z" }],
        });
        assert_eq!(
            derive_trust_tier(&edited_after_review),
            OkfTrustTier::Unverified
        );

        // Stale human review + current `team:` / `process:` / `<producer>/<version>` -> MachineConfirmed only!
        for verifier in [
            "team:finance-fpa",
            "process:finance-nightly",
            "verifier_bot/1.0",
            "org:audit-board",
        ] {
            let fm = json!({
                "type": "Metric",
                "generated": { "by": "reference_agent/gemini-2.5-pro", "at": "2026-06-26T00:00:00Z" },
                "verified": [
                    { "by": "human:ahormati", "at": "2026-06-25T09:00:00Z" },
                    { "by": verifier, "at": "2026-06-26T02:00:00Z" },
                ],
            });
            assert_eq!(
                derive_trust_tier(&fm),
                OkfTrustTier::MachineConfirmed,
                "{verifier} must grant MachineConfirmed and never HumanReviewed"
            );
        }

        // Bare date `verified.at` ("2026-06-25" = 00:00:00Z) before midday `generated.at` is stale.
        let bare_date_before_edit = json!({
            "type": "Note",
            "generated": { "by": "human:alice", "at": "2026-06-25T12:00:00Z" },
            "verified": [{ "by": "human:bob", "at": "2026-06-25" }],
        });
        assert_eq!(
            derive_trust_tier(&bare_date_before_edit),
            OkfTrustTier::Unverified
        );

        // Absent `generated` or absent `generated.at` treats valid `verified` events as current (§5.3).
        assert_eq!(
            derive_trust_tier(&json!({
                "type": "Note",
                "verified": [{ "by": "human:bob", "at": "2026-06-25" }],
            })),
            OkfTrustTier::HumanReviewed
        );
        assert_eq!(
            derive_trust_tier(&json!({
                "type": "Note",
                "generated": { "by": "process:ai-memory/3.7.0" },
                "verified": [{ "by": "team:core", "at": "2026-06-25" }],
            })),
            OkfTrustTier::MachineConfirmed
        );

        // Malformed `generated.at` fails closed to Unverified.
        assert_eq!(
            derive_trust_tier(&json!({
                "type": "Note",
                "generated": { "by": "human:alice", "at": "not-a-timestamp" },
                "verified": [{ "by": "human:bob", "at": "2026-06-25T09:00:00Z" }],
            })),
            OkfTrustTier::Unverified
        );
    }

    #[test]
    fn resolve_okf_path_handles_dir_relative_root_relative_escapes_and_v02_fallback() {
        // §6.2 dir-relative resolution in v0.3.
        assert_eq!(
            resolve_okf_path("metrics/old.md", "gross-margin.md", Some("0.3")).as_deref(),
            Some("metrics/gross-margin.md")
        );
        assert_eq!(
            resolve_okf_path("metrics/old.md", "./gross-margin.md", Some("0.3")).as_deref(),
            Some("metrics/gross-margin.md")
        );
        assert_eq!(
            resolve_okf_path("metrics/old.md", "../computations/revenue.md", Some("0.3"))
                .as_deref(),
            Some("computations/revenue.md")
        );
        assert_eq!(
            resolve_okf_path("metrics/old.md", "my%20metric.md", Some("0.3")).as_deref(),
            Some("metrics/my metric.md")
        );

        // §6 `/` bundle-root-relative resolution.
        assert_eq!(
            resolve_okf_path("metrics/old.md", "/metrics/gross-margin.md", Some("0.3")).as_deref(),
            Some("metrics/gross-margin.md")
        );

        // §12.1 v0.2 fallback for bare bundle-root paths.
        assert_eq!(
            resolve_okf_path(
                "computations/revenue.md",
                "references/skills/run-on-bq.md",
                Some("0.2")
            )
            .as_deref(),
            Some("references/skills/run-on-bq.md")
        );
        assert_eq!(
            resolve_okf_path_in_bundle(
                "computations/revenue.md",
                "references/skills/run-on-bq.md",
                Some("0.2"),
                |p| p == "references/skills/run-on-bq.md",
            )
            .as_deref(),
            Some("references/skills/run-on-bq.md")
        );
        // Dir-relative still wins first in v0.2 when a sibling file exists!
        assert_eq!(
            resolve_okf_path_in_bundle("tables/orders.md", "customers.md", Some("0.2"), |p| {
                p == "tables/customers.md"
            })
            .as_deref(),
            Some("tables/customers.md")
        );
        // In v0.3, bare path that only exists at bundle root does NOT fall back.
        assert_eq!(
            resolve_okf_path_in_bundle(
                "computations/revenue.md",
                "references/skills/run-on-bq.md",
                Some("0.3"),
                |p| p == "references/skills/run-on-bq.md",
            ),
            None
        );

        // Escape and unsafe-path rejections across both versions.
        for bad in [
            "",
            "../../secret.md",
            "/../secret.md",
            "%2e%2e/%2e%2e/secret.md",
            "notes/%2e%2e/%2e%2e/%2e%2e/secret.md",
            "C:/secret.md",
            "/C:/secret.md",
            "notes\\secret.md",
            "notes\0secret.md",
            "notes/%00secret.md",
            "https://example.com/a.md",
            "//evil.example/a.md",
            "metrics/",
        ] {
            assert_eq!(
                resolve_okf_path("metrics/old.md", bad, Some("0.3")),
                None,
                "v0.3 must reject {bad:?}"
            );
            assert_eq!(
                resolve_okf_path("metrics/old.md", bad, Some("0.2")),
                None,
                "v0.2 must reject {bad:?}"
            );
        }
    }

    #[test]
    fn superseded_by_and_path_fields_validate_and_reject_bundle_escapes() {
        assert_eq!(
            validate_superseded_by("metrics/old.md", &json!("/metrics/new.md")).unwrap(),
            Some("metrics/new.md".into())
        );
        assert_eq!(
            validate_superseded_by("metrics/old.md", &json!("new.md")).unwrap(),
            Some("metrics/new.md".into())
        );
        assert_eq!(
            validate_superseded_by("metrics/old.md", &json!("../decisions/new.md")).unwrap(),
            Some("decisions/new.md".into())
        );
        assert!(validate_superseded_by("metrics/old.md", &json!("../../secret.md")).is_err());
        assert!(validate_superseded_by("metrics/old.md", &json!("")).is_err());
        assert!(validate_superseded_by("metrics/old.md", &json!("C:/secret.md")).is_err());
        assert!(validate_superseded_by("metrics/old.md", &json!("a\0b.md")).is_err());
        assert!(
            validate_superseded_by("metrics/old.md", &json!("https://example.com/x.md")).is_err()
        );

        // Attested Computation path fields (§6.2, §10.2) accept both `/`-prefixed and dir-relative
        // paths and reject bundle-root escapes.
        let valid_comp = json!({
            "type": "Attested Computation",
            "status": "deprecated",
            "superseded_by": "revenue-v2.md",
            "runtime": "bigquery",
            "computation": "../references/sql/revenue.sql",
            "executor": { "resource": "/references/skills/run-on-bq.md" },
            "attester": { "resource": "../references/attesters/sql-equality.py" },
            "sources": [
                { "resource": "https://wiki.acme/policy", "author": "team:finance-fpa" },
                { "resource": "all queries in BigQuery project acme" },
            ],
        });
        validate_concept_frontmatter("computations/revenue.md", &valid_comp, Some("0.3")).unwrap();

        for (field_patch, label) in [
            (json!({"computation": "../../secret.sql"}), "computation"),
            (
                json!({"executor": {"resource": "../../secret.sh"}}),
                "executor.resource",
            ),
            (
                json!({"attester": {"resource": "/../secret.py"}}),
                "attester.resource",
            ),
            (
                json!({"sources": [{"resource": "../../secret.md"}]}),
                "sources[0].resource",
            ),
        ] {
            let mut bad = valid_comp.clone();
            for (k, v) in field_patch.as_object().unwrap() {
                bad[k] = v.clone();
            }
            assert!(
                validate_concept_frontmatter("computations/revenue.md", &bad, Some("0.3")).is_err(),
                "{label} escaping bundle root must fail validation"
            );
        }
    }

    #[test]
    fn root_index_validation_and_preservation_support_v02_and_v03_metadata() {
        assert_eq!(validate_root_index_frontmatter(&Value::Null).unwrap(), None);
        assert_eq!(
            validate_root_index_frontmatter(&json!({"okf_version": "0.2"})).unwrap(),
            Some("0.2".into())
        );
        let rich = json!({
            "okf_version": "0.2",
            "title": "Acme finance",
            "description": "Sanctioned metrics and computations.",
            "license": "CC-BY-4.0",
            "x-acme-owner": "team:finance-fpa",
        });
        assert_eq!(
            validate_root_index_frontmatter(&rich).unwrap(),
            Some("0.2".into())
        );

        let rebuilt = build_root_index_frontmatter_entries(Some(&rich));
        assert_eq!(
            rebuilt,
            vec![
                ("okf_version".into(), json!("0.3")),
                ("title".into(), json!("Acme finance")),
                (
                    "description".into(),
                    json!("Sanctioned metrics and computations.")
                ),
                ("license".into(), json!("CC-BY-4.0")),
                ("x-acme-owner".into(), json!("team:finance-fpa")),
            ]
        );

        assert!(validate_root_index_frontmatter(&json!({"okf_version": "0.1"})).is_err());
        assert!(validate_root_index_frontmatter(&json!({"okf_version": 0.3})).is_err());
        assert!(validate_root_index_frontmatter(&json!({"type": "Note"})).is_err());
        assert!(validate_root_index_frontmatter(&json!({"license": "../secret"})).is_err());
        assert!(validate_root_index_frontmatter(&json!({"unknown_key": true})).is_err());
    }

    #[test]
    fn classify_okf_markdown_handles_reserved_and_non_concept_files() {
        assert_eq!(
            classify_and_validate_okf_markdown("index.md", &json!({"okf_version": "0.3"}), None)
                .unwrap(),
            OkfMarkdownKind::RootIndex
        );
        assert_eq!(
            classify_and_validate_okf_markdown("metrics/index.md", &Value::Null, None).unwrap(),
            OkfMarkdownKind::SubdirIndex
        );
        assert!(
            classify_and_validate_okf_markdown(
                "metrics/index.md",
                &json!({"okf_version": "0.3"}),
                None
            )
            .is_err()
        );
        assert_eq!(
            classify_and_validate_okf_markdown("log.md", &Value::Null, None).unwrap(),
            OkfMarkdownKind::Log
        );
        assert!(
            classify_and_validate_okf_markdown("log.md", &json!({"title": "Log"}), None).is_err()
        );
        assert_eq!(
            classify_and_validate_okf_markdown("README.md", &Value::Null, None).unwrap(),
            OkfMarkdownKind::NonConceptDoc
        );
        assert_eq!(
            classify_and_validate_okf_markdown("log-2026-09.md", &Value::Null, None).unwrap(),
            OkfMarkdownKind::NonConceptDoc
        );
    }

    #[test]
    fn an_explicit_type_is_never_overwritten() {
        let mut fm = json!({"type": "Custom Thing"});
        conform_frontmatter("notes/x.md", &mut fm);
        assert_eq!(fm["type"], "Custom Thing");
    }

    #[test]
    fn an_empty_type_is_repaired() {
        let mut fm = json!({"type": "  "});
        conform_frontmatter("gotchas/x.md", &mut fm);
        assert_eq!(fm["type"], "Gotcha");
    }

    #[test]
    fn generated_at_round_trip_is_invisible_to_the_idempotency_projection() {
        let mut fm = json!({"title": "T"});
        conform_frontmatter("notes/x.md", &mut fm);
        let before = strip_generated_at(&fm);
        stamp_generated_at(&mut fm, "2026-09-01T12:00:00Z");
        assert_eq!(fm["generated"]["at"], "2026-09-01T12:00:00Z");
        assert_eq!(strip_generated_at(&fm), before);
    }

    #[test]
    fn an_llm_model_identity_becomes_generated_by() {
        let mut fm = json!({"generated_by_model": "openai-compat/qwen3:32b"});
        conform_frontmatter("sessions/x.md", &mut fm);
        assert_eq!(fm["generated"]["by"], "openai-compat/qwen3:32b");
    }

    #[test]
    fn sources_author_uses_the_process_actor_form() {
        // OKF §7's actor grammar requires `<producer>/<version>` for an
        // agent or `<scheme>:<id>` (`process:<id>`) for an automated process;
        // a bare agent name like `claude-code` matches neither. We don't track
        // a per-harness semantic version, so `process:<agent>` is the honest
        // choice, not a fabricated version.
        let mut fm = json!({
            "session_id": "0192aaaa-0000-7000-8000-000000000000",
            "agent": "codex",
        });
        conform_frontmatter("sessions/x.md", &mut fm);
        assert_eq!(fm["sources"][0]["author"], "process:codex");
    }

    #[test]
    fn conformance_verdict_requires_a_non_empty_type() {
        assert!(!is_conformant(&json!({})));
        assert!(!is_conformant(&json!({"type": ""})));
        assert!(is_conformant(&json!({"type": "Note"})));
    }
}
