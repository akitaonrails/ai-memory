//! Privacy strip — redacts secrets before they reach durable storage.
//!
//! Two surfaces live here:
//!
//! - [`Sanitizer`] is a stateful, config-driven scrubber. Build it once
//!   at startup from `SanitizeConfig` and pass `Arc<Sanitizer>` to every
//!   subsystem that writes user-facing text to disk (hook ingress,
//!   consolidator, wiki writer, MCP `memory_handoff_begin`).
//! - [`Sanitized<T>`] is the typed boundary: the *only* way to construct
//!   one is through [`Sanitized::new`], which forces the caller to hand
//!   over an already-scrubbed value. Without this, you can't accidentally
//!   persist raw text by skipping the sanitizer.
//!
//! ## What we redact
//!
//! Built-in patterns cover bearer tokens, vendor-prefixed API keys
//! (Anthropic / OpenAI / OpenRouter sk-…, Stripe sk_/rk_ live and test keys,
//! all GitHub token prefixes ghp_/gho_/ghu_/ghs_/ghr_ and fine-grained
//! github_pat_…, GitLab glpat-/gldt-/glrt-… tokens, npm npm_… and PyPI
//! pypi-… tokens, Google AIza… and AQ.Ab… plus OAuth refresh tokens 1//…, Meta /
//! Facebook Graph EAA…, Telegram bot tokens, GoHighLevel pit-…, Slack
//! xoxb/xoxp…, AWS AKIA/ASIA…), PEM-bracketed private
//! keys, URL-embedded credentials (`postgres://user:pass@host`,
//! `redis://:pass@host`), Hugging Face, SendGrid, Vault, DigitalOcean,
//! Databricks, Shopify and Atlassian tokens, Google ya29.…/GOCSPX-…,
//! webhook signing secrets and Slack/Discord webhook URLs, age identities,
//! presigned-URL signatures, `curl -u user:pass`, `--password VALUE`,
//! `.netrc` passwords, npm's `_auth` and Docker's `"auth"`,
//! dotless base64 JSON tokens (Cloudflare tunnel tokens), Rails' and
//! Phoenix's `secret_key_base`, and anything
//! matching the generic `*_(KEY|KEY_ID|TOKEN|SECRET|PASSWORD|CREDENTIAL|
//! PEPPER|SALT|…)=value` shape. Operators can extend the list via
//! `[sanitize].extra_patterns` and exempt substrings via
//! `[sanitize].allowlist` — the allowlist is checked *per match*, so a
//! pattern still runs but an allowlisted span survives unchanged.
//!
//! Private keys come first: complete PEM and PGP armor blocks, and a block
//! cut off before its end line (`head` of a key file, a truncated tool
//! result) as long as at least one key-body line follows the header. A
//! sentence that only names a header has no body line and survives. The
//! allowlist never exempts a private key.
//!
//! Invisible formatting characters (Unicode `Default_Ignorable_Code_Point`:
//! zero-width spaces and joiners, soft hyphens, variation selectors, …) do
//! not hide a credential from the patterns. When the text carries any, each
//! pattern also runs over a copy with them removed and the match is mapped
//! back to the original span, invisible characters included. Text that
//! matches nothing is stored byte for byte, so emoji sequences and scripts
//! that need joiners (Persian, the Indic scripts) are never altered.
//!
//! Terminal escape sequences, NUL and bidi overrides are stripped rather
//! than redacted: they are not secrets, but stored text is replayed to a
//! terminal by the CLI, and a NUL makes the markdown file binary. Tag
//! characters outside an emoji flag sequence, a byte-order mark after the
//! start of the text, and the invisible math operators are stripped too:
//! captured prose has no use for them, and they can carry text a reader
//! never sees.
//!
//! ## What we deliberately do not catch
//!
//! Standalone high-entropy strings (e.g. a 32-char random hex) cannot
//! be safely redacted without knowing their structure — too many false
//! positives. Operators who care about that level of paranoia should
//! add a custom pattern via `extra_patterns`. ai-memory's own root bearer
//! is such a string: it is caught under a `token` key (a hook spool entry)
//! or behind `Bearer`, not printed alone (`cat` of its token file).
//!
//! Passwords are caught under a password-like key. A password in prose
//! ("the db password is …") has no shape to match, and an unquoted,
//! all-letter `passphrase` or value after `--password` reads like prose too.
//!
//! Look-alike characters (full-width `ｓｋ－…`, other confusables) are not
//! folded: matching does not apply NFKC normalization.

use std::sync::{Arc, OnceLock};

use regex::Regex;
use tracing::debug;

use crate::{MessageEdit, NewAgentMessage, NewHandoff, NewObservation};

/// Universal durable-body ceiling for lifecycle observations. Event adapters
/// may impose smaller limits, but no sanitized observation can cross the store
/// boundary above 16 KiB.
pub const OBSERVATION_BODY_MAX_BYTES: usize = 16 * 1024;

/// ANSI/VT escape sequences: CSI (`ESC [ ... final`), OSC (`ESC ] ... BEL` or
/// `ESC \\`), and the two-character forms. Removed whole, so a colour code
/// does not leave `[31m` behind as text.
const ESCAPE_SEQUENCES: &str =
    r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]";

/// How a built-in rule's match can swallow an immediately following recognised
/// key when no separator sits between them (#3353).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EmbeddedKeyTrim {
    None,
    /// Unquoted key/value, bearer or password rule whose value class can run
    /// straight into another key (`password=secret1password: secret2`).
    UnquotedValue,
    /// Open-ended vendor token (`sk-…`, `ghp_…`, …) whose character class does
    /// not include `:`/`=` but can swallow a glued key name directly before
    /// its delimiter (`sk-…password: secret2`).
    TrailingKeyAtEnd,
}

fn classify_embedded_key_trim(raw_pattern: &str, label: &str, is_custom: bool) -> EmbeddedKeyTrim {
    if is_custom {
        return EmbeddedKeyTrim::None;
    }
    match label {
        "bearer_token" | "cli_password" | "env_secret" => EmbeddedKeyTrim::UnquotedValue,
        "password"
            if raw_pattern.contains(r"\bmachine")
                || raw_pattern.starts_with(r#"(?i)(?:passphrase|pwd)"#) =>
        {
            EmbeddedKeyTrim::UnquotedValue
        }
        "auth_header"
            if !raw_pattern.contains("(?i:_auth)")
                && !raw_pattern.ends_with(r#"\\*""#)
                && !raw_pattern.ends_with('\'') =>
        {
            EmbeddedKeyTrim::UnquotedValue
        }
        "api_key" | "stripe_key" | "github_token" | "bedrock_key" | "gitlab_token"
        | "npm_token" | "pypi_token" | "ai_memory_key" | "google_api_key" | "google_oauth"
        | "meta_token" | "slack_token" | "huggingface_token" | "webhook_secret"
        | "sendgrid_key" | "vault_token" | "databricks_token" | "atlassian_token" | "age_key" => {
            EmbeddedKeyTrim::TrailingKeyAtEnd
        }
        _ => EmbeddedKeyTrim::None,
    }
}

/// Closing quote sitting at the start of `slice` before a key delimiter, if
/// any.
fn closing_quote_before_delim(slice: &str) -> Option<u8> {
    let bytes = slice.as_bytes();
    let mut i = 0;
    while matches!(bytes.get(i), Some(b'\\')) {
        i += 1;
    }
    match bytes.get(i) {
        Some(&q @ (b'"' | b'\'')) => Some(q),
        _ => None,
    }
}

fn ends_with_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len()
        && haystack[haystack.len() - needle.len()..].eq_ignore_ascii_case(needle)
}

fn is_recognised_quoted_key_name(name: &str) -> bool {
    if name.eq_ignore_ascii_case("auth") || name.eq_ignore_ascii_case("_auth") {
        return true;
    }
    let bytes = name.as_bytes();
    const EXACT: &[&[u8]] = &[
        b"aws_bearer_token_bedrock",
        b"secret_key_base",
        b"authentication",
        b"authorization",
        b"credentials",
        b"credential",
        b"passphrase",
        b"accountkey",
        b"authtoken",
        b"password",
        b"passwd",
        b"apikey",
        b"secret",
        b"token",
        b"pwd",
    ];
    if EXACT.iter().any(|kw| bytes.eq_ignore_ascii_case(kw)) {
        return true;
    }
    let starts = unquoted_key_starts_before(bytes, 0);
    starts[0].is_some() || starts[1].is_some()
}

/// Up to two candidate key start offsets (relative to `base`, the start of
/// `tail`) for a recognised unquoted key ending at the end of `tail`. Mirrors
/// `companions/ai-memory-client/src/scrub.rs`.
fn unquoted_key_starts_before(tail: &[u8], base: usize) -> [Option<usize>; 2] {
    let len = tail.len();
    let mut cand_a: Option<usize> = None;

    const LONG_KEYWORDS: &[&[u8]] = &[
        b"aws_bearer_token_bedrock",
        b"secret_key_base",
        b"authentication",
        b"authorization",
        b"credentials",
        b"credential",
        b"passphrase",
        b"accountkey",
        b"authtoken",
        b"password",
        b"passwd",
        b"apikey",
        b"_auth",
    ];
    for kw in LONG_KEYWORDS {
        if ends_with_ascii_ci(tail, kw) {
            cand_a = Some(base + len - kw.len());
            break;
        }
    }

    if cand_a.is_none() {
        const SUFFIXES: &[&[u8]] = &[b"secret", b"token", b"key"];
        const AUTH_WORDS: &[&[u8]] = &[
            b"subscription",
            b"security",
            b"consumer",
            b"private",
            b"session",
            b"refresh",
            b"access",
            b"secret",
            b"client",
            b"bearer",
            b"auth",
            b"api",
            b"app",
        ];
        'auth: for suf in SUFFIXES {
            if !ends_with_ascii_ci(tail, suf) {
                continue;
            }
            let mut pre = &tail[..len - suf.len()];
            if pre.last().is_some_and(|&b| b == b'-' || b == b'_') {
                pre = &pre[..pre.len() - 1];
            }
            for word in AUTH_WORDS {
                if ends_with_ascii_ci(pre, word) {
                    cand_a = Some(base + pre.len() - word.len());
                    break 'auth;
                }
            }
        }
    }

    if cand_a.is_none() {
        for kw in [b"secret".as_slice(), b"token".as_slice(), b"pwd".as_slice()] {
            if ends_with_ascii_ci(tail, kw) {
                cand_a = Some(base + len - kw.len());
                break;
            }
        }
    }

    let mut cand_b: Option<usize> = None;
    const ENV_CI_SUFFIXES: &[&[u8]] = &[
        b"_private_key",
        b"_credentials",
        b"_credential",
        b"_password",
        b"_passwd",
        b"_secret",
        b"_token",
        b"_key",
    ];
    const ENV_UPPER_SUFFIXES: &[&[u8]] = &[
        b"_SIGNING_KEY",
        b"_PASSPHRASE",
        b"_KEY_ID",
        b"_PEPPER",
        b"_SALT",
        b"_PASS",
        b"_PWD",
    ];
    for suf in ENV_CI_SUFFIXES {
        if ends_with_ascii_ci(tail, suf) {
            let mut p = len - suf.len();
            while p > 0 && (tail[p - 1].is_ascii_digit() || tail[p - 1] == b'_') {
                p -= 1;
            }
            if p > 0 && tail[p - 1].is_ascii_alphabetic() {
                cand_b = Some(base + p - 1);
            }
            break;
        }
    }
    if cand_b.is_none() {
        for suf in ENV_UPPER_SUFFIXES {
            if tail.ends_with(suf) {
                let mut p = len - suf.len();
                while p > 0 && (tail[p - 1].is_ascii_digit() || tail[p - 1] == b'_') {
                    p -= 1;
                }
                if p > 0 && tail[p - 1].is_ascii_uppercase() {
                    cand_b = Some(base + p - 1);
                }
                break;
            }
        }
    }

    if cand_b == cand_a {
        cand_b = None;
    }
    if cand_a.is_none() {
        [cand_b, None]
    } else {
        [cand_a, cand_b]
    }
}

/// Byte length of one or more consecutive client or server redaction markers
/// at the start of `rest` (`[REDACTED]`, `[REDACTED CREDENTIAL]`,
/// `[REDACTED PRIVATE KEY]`, `[REDACTED:<label>]`).
fn leading_redacted_markers_len(mut rest: &str) -> usize {
    let mut consumed = 0;
    loop {
        if let Some(marker) = [
            "[REDACTED CREDENTIAL]",
            "[REDACTED PRIVATE KEY]",
            "[REDACTED]",
        ]
        .into_iter()
        .find(|m| rest.starts_with(m))
        {
            consumed += marker.len();
            rest = &rest[marker.len()..];
            continue;
        }
        if rest.starts_with("[REDACTED:")
            && let Some(close) = rest.find(']')
            && close > "[REDACTED:".len()
            && rest["[REDACTED:".len()..close]
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'_')
        {
            consumed += close + 1;
            rest = &rest[close + 1..];
            continue;
        }
        break;
    }
    consumed
}

/// Whether `name` is an exact known key name or an all-uppercase env key
/// (`OPENAI_API_KEY`, `DB_PASS`, …) without arbitrary leading junk.
fn is_exact_unquoted_key_name(name: &str) -> bool {
    if name.eq_ignore_ascii_case("auth") || name.eq_ignore_ascii_case("_auth") {
        return true;
    }
    const EXACT: &[&str] = &[
        "aws_bearer_token_bedrock",
        "secret_key_base",
        "authentication",
        "authorization",
        "credentials",
        "credential",
        "passphrase",
        "accountkey",
        "authtoken",
        "password",
        "passwd",
        "apikey",
        "secret",
        "token",
        "pwd",
    ];
    if EXACT.iter().any(|kw| name.eq_ignore_ascii_case(kw)) {
        return true;
    }
    let bytes = name.as_bytes();
    if bytes.first().is_some_and(u8::is_ascii_uppercase)
        && bytes
            .iter()
            .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        const SUFS: &[&[u8]] = &[
            b"_PRIVATE_KEY",
            b"_CREDENTIALS",
            b"_CREDENTIAL",
            b"_SIGNING_KEY",
            b"_PASSPHRASE",
            b"_PASSWORD",
            b"_PASSWD",
            b"_SECRET",
            b"_KEY_ID",
            b"_PEPPER",
            b"_TOKEN",
            b"_SALT",
            b"_PASS",
            b"_KEY",
            b"_PWD",
        ];
        if SUFS
            .iter()
            .any(|suf| bytes.len() > suf.len() && bytes.ends_with(suf))
        {
            return true;
        }
    }
    false
}

/// Whether `name` is a short all-uppercase env key (prefix before `_SUFFIX`
/// strictly shorter than the 6-char secret floor, e.g. `DB_PASS`, `MY_KEY`),
/// so an assignment like `DB_PASS=DB_PASS=[REDACTED:…]` never splits `DB_PASS`
/// into `D` + `B_PASS`.
fn is_short_upper_env_key(name: &str) -> bool {
    let bytes = name.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_uppercase)
        || !bytes
            .iter()
            .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return false;
    }
    const SUFS: &[&[u8]] = &[
        b"_PRIVATE_KEY",
        b"_CREDENTIALS",
        b"_CREDENTIAL",
        b"_SIGNING_KEY",
        b"_PASSPHRASE",
        b"_PASSWORD",
        b"_PASSWD",
        b"_SECRET",
        b"_KEY_ID",
        b"_PEPPER",
        b"_TOKEN",
        b"_SALT",
        b"_PASS",
        b"_KEY",
        b"_PWD",
    ];
    SUFS.iter()
        .any(|suf| bytes.ends_with(suf) && bytes.len() > suf.len() && bytes.len() - suf.len() < 6)
}

fn embedded_key_starts_before(
    view: &str,
    val_start: usize,
    key_end: usize,
    closing_quote: Option<u8>,
) -> [Option<usize>; 2] {
    if key_end <= val_start {
        return [None, None];
    }
    let bytes = view.as_bytes();
    let mlen = leading_redacted_markers_len(&view[val_start..key_end]);
    if mlen > 0 {
        let after = val_start + mlen;
        if after < key_end && is_exact_unquoted_key_name(&view[after..key_end]) {
            return [Some(after), None];
        }
    }
    if closing_quote.is_none()
        && is_short_upper_env_key(&view[val_start..key_end])
        && embedded_redacted_marker_end(&view[val_start..]).is_some()
    {
        return [Some(val_start), None];
    }
    if let Some(q) = closing_quote {
        let mut name_start = key_end;
        let floor = key_end.saturating_sub(128).max(val_start);
        while name_start > floor
            && (bytes[name_start - 1].is_ascii_alphanumeric()
                || matches!(bytes[name_start - 1], b'_' | b'-'))
        {
            name_start -= 1;
        }
        if name_start < key_end && name_start > val_start && bytes[name_start - 1] == q {
            let mut open_start = name_start - 1;
            if q == b'"' {
                while open_start > val_start && bytes[open_start - 1] == b'\\' {
                    open_start -= 1;
                }
            }
            if is_recognised_quoted_key_name(&view[name_start..key_end]) {
                return [Some(open_start), None];
            }
            return [None, None];
        }
    }
    unquoted_key_starts_before(&bytes[val_start..key_end], val_start)
}

struct EmbeddedKeySite {
    starts: [Option<usize>; 2],
    delim_pos: usize,
}

fn find_embedded_key_sites(
    view: &str,
    val_start: usize,
    val_end: usize,
    include_val_end: bool,
) -> Vec<EmbeddedKeySite> {
    let bytes = view.as_bytes();
    let mut sites = Vec::new();
    for (rel, &b) in bytes[val_start..val_end].iter().enumerate() {
        if b != b'=' && b != b':' {
            continue;
        }
        let i = val_start + rel;
        let (key_end, closing_quote) = if i > val_start && bytes[i - 1] == b'\'' {
            (i - 1, Some(b'\''))
        } else if i > val_start && bytes[i - 1] == b'"' {
            let mut q_start = i - 1;
            while q_start > val_start && bytes[q_start - 1] == b'\\' {
                q_start -= 1;
            }
            (q_start, Some(b'"'))
        } else {
            (i, None)
        };
        let starts = embedded_key_starts_before(view, val_start, key_end, closing_quote);
        if starts[0].is_some() {
            sites.push(EmbeddedKeySite {
                starts,
                delim_pos: i,
            });
        }
    }
    if include_val_end && val_end < view.len() {
        if starts_with_key_delimiter(&view[val_end..]) {
            let closing_quote = closing_quote_before_delim(&view[val_end..]);
            let starts = embedded_key_starts_before(view, val_start, val_end, closing_quote);
            if starts[0].is_some() {
                sites.push(EmbeddedKeySite {
                    starts,
                    delim_pos: val_end,
                });
            }
        } else if ends_with_ascii_ci(&bytes[val_start..val_end], b"bearer")
            && bytes[val_end].is_ascii_whitespace()
        {
            sites.push(EmbeddedKeySite {
                starts: [Some(val_end - "bearer".len()), None],
                delim_pos: val_end,
            });
        }
    }
    sites
}

fn leading_key_quote_len(slice: &str) -> usize {
    let bytes = slice.as_bytes();
    if bytes.first() == Some(&b'\'')
        && bytes
            .get(1)
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return 1;
    }
    let mut i = 0;
    while matches!(bytes.get(i), Some(b'\\')) {
        i += 1;
    }
    if bytes.get(i) == Some(&b'"')
        && bytes
            .get(i + 1)
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return i + 1;
    }
    0
}

/// If `slice` begins with `<key><sep>[REDACTED…]` (an already-redacted client
/// or server marker), return the byte end of that marker so an earlier key's
/// value stops before the marker without absorbing it.
fn embedded_redacted_marker_end(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let i = if slice.len() > "bearer".len()
        && bytes[.."bearer".len()].eq_ignore_ascii_case(b"bearer")
        && bytes["bearer".len()].is_ascii_whitespace()
    {
        let mut j = "bearer".len();
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        j
    } else {
        let inner_off = leading_key_quote_len(slice);
        let mut j = inner_off;
        while j < bytes.len()
            && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'-'))
        {
            j += 1;
        }
        if j == inner_off {
            return None;
        }
        while matches!(bytes.get(j), Some(b'\\')) {
            j += 1;
        }
        if matches!(bytes.get(j), Some(b'"' | b'\'')) {
            j += 1;
        }
        while matches!(bytes.get(j), Some(b' ' | b'\t')) {
            j += 1;
        }
        match bytes.get(j) {
            Some(b'=') => {
                j += 1;
                if bytes.get(j) == Some(&b'>') {
                    j += 1;
                }
            }
            Some(b':') => j += 1,
            _ => return None,
        }
        while matches!(bytes.get(j), Some(b' ' | b'\t')) {
            j += 1;
        }
        while matches!(bytes.get(j), Some(b'\\')) {
            j += 1;
        }
        if matches!(bytes.get(j), Some(b'"' | b'\'')) {
            j += 1;
        }
        j
    };
    let mlen = leading_redacted_markers_len(&slice[i..]);
    if mlen == 0 {
        return None;
    }
    let mut after = i + mlen;
    while matches!(bytes.get(after), Some(b'\\')) {
        after += 1;
    }
    if matches!(bytes.get(after), Some(b'"' | b'\'')) {
        after += 1;
    }
    if bytes.get(after).is_none_or(|b| {
        b.is_ascii_whitespace() || matches!(b, b',' | b';' | b'"' | b'\'' | b']' | b'}' | b')')
    }) {
        return Some(after);
    }
    None
}

struct AnchoredKvRule {
    pattern_index: usize,
    re: Regex,
    keeps_quote: bool,
    uppercase_only: bool,
    requires_token_prefix: bool,
    requires_skb_prefix: bool,
    requires_auth_prefix: bool,
    requires_bearer_prefix: bool,
}

fn anchored_kv_rules() -> &'static [AnchoredKvRule] {
    static RULES: OnceLock<Vec<AnchoredKvRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        BUILTIN_PATTERNS
            .iter()
            .enumerate()
            .filter_map(|(pattern_index, (raw, label))| {
                if *label == "bearer_token" {
                    let re = Regex::new(&format!(r"\A(?:{raw})")).ok()?;
                    return Some(AnchoredKvRule {
                        pattern_index,
                        re,
                        keeps_quote: false,
                        uppercase_only: false,
                        requires_token_prefix: false,
                        requires_skb_prefix: false,
                        requires_auth_prefix: false,
                        requires_bearer_prefix: true,
                    });
                }
                if pattern_index < CREDENTIAL_TIER_END
                    || !matches!(*label, "password" | "auth_header" | "env_secret")
                {
                    return None;
                }
                if raw.starts_with("(?i);") || raw.contains(r"\bmachine") {
                    return None;
                }
                let keeps_quote = raw.contains("(?i:_auth)");
                let uppercase_only = raw.starts_with(r"\b");
                let requires_token_prefix =
                    *label == "auth_header" && raw.contains("(?P<secret>token");
                let requires_skb_prefix = raw.starts_with(r"(?i)\bsecret_key_base");
                let requires_auth_prefix = keeps_quote;
                let re = Regex::new(&format!(r"\A(?:{raw})")).ok()?;
                Some(AnchoredKvRule {
                    pattern_index,
                    re,
                    keeps_quote,
                    uppercase_only,
                    requires_token_prefix,
                    requires_skb_prefix,
                    requires_auth_prefix,
                    requires_bearer_prefix: false,
                })
            })
            .collect()
    })
}

/// Start of the unquoted value (or glued tail after a closing quote) inside a
/// server match `view[whole_start..whole_end]`, or `None` when the match is
/// cleanly enclosed in quotes and cannot swallow a following key.
fn server_unquoted_scan_start(
    view: &str,
    pattern: &Pattern,
    whole_start: usize,
    whole_end: usize,
    secret_start: usize,
    value_start: Option<usize>,
) -> Option<usize> {
    if pattern.label == "bearer_token" {
        let mut i = whole_start + "bearer".len();
        let bytes = view.as_bytes();
        while i < whole_end && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        return (i < whole_end).then_some(i);
    }
    if pattern.label == "cli_password" {
        if pattern.re.as_str().starts_with(r"\bcurl") {
            let raw = &view[secret_start..whole_end];
            if raw.starts_with(['"', '\'']) {
                return None;
            }
            let colon = raw.find(':')?;
            let after = secret_start + colon + 1;
            let pass = &view[after..whole_end];
            if pass.starts_with('\'') || pass.trim_start_matches('\\').starts_with('"') {
                return None;
            }
            return (after < whole_end).then_some(after);
        }
        let raw = &view[secret_start..whole_end];
        if raw.starts_with('\'') || raw.trim_start_matches('\\').starts_with('"') {
            return None;
        }
        return (secret_start < whole_end).then_some(secret_start);
    }
    if let Some(vs) = value_start {
        let raw = &view[vs..whole_end];
        if raw.starts_with('\'') || raw.trim_start_matches('\\').starts_with('"') {
            return None;
        }
        return (vs < whole_end).then_some(vs);
    }
    // `auth_header` unquoted, bare `token` unquoted, or `env_secret` with
    // `env_secret_value!()`: locate the first `=`/`:` after the key name.
    let bytes = view.as_bytes();
    let mut i = whole_start;
    while i < whole_end && bytes[i] != b'=' && bytes[i] != b':' {
        i += 1;
    }
    if i >= whole_end {
        return None;
    }
    if bytes[i] == b'=' && bytes.get(i + 1) == Some(&b'>') {
        i += 2;
    } else {
        i += 1;
    }
    while i < whole_end && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= whole_end {
        return None;
    }
    if pattern.label == "env_secret" {
        let rest = &view[i..whole_end];
        // Double-quoted `env_secret_value!()`: skip the quoted body; only scan
        // a shell-concatenated tail after the closing quote (if any).
        let bs = rest.bytes().take_while(|&b| b == b'\\').count();
        if rest.as_bytes().get(bs) == Some(&b'"') {
            let mut j = i + bs + 1;
            while j < whole_end {
                if bytes[j] == b'\\' && j + 1 < whole_end {
                    j += 2;
                } else if bytes[j] == b'"' {
                    return (j + 1 < whole_end).then_some(j + 1);
                } else {
                    j += 1;
                }
            }
            return None;
        }
        // Single-quoted `env_secret_value!()`: skip the quoted body; only scan
        // a glued tail after the closing quote.
        if bytes[i] == b'\'' {
            let mut j = i + 1;
            while j < whole_end {
                if bytes[j] == b'\\' && j + 1 < whole_end {
                    j += 2;
                } else if bytes[j] == b'\'' {
                    // Check POSIX `'\''` or `'"'"'` inner quote escapes.
                    let after_q = &view[j + 1..whole_end];
                    let slash_run = after_q.bytes().take_while(|&b| b == b'\\').count();
                    if slash_run > 0
                        && after_q.as_bytes().get(slash_run..slash_run + 2) == Some(b"''")
                    {
                        j += 1 + slash_run + 2;
                        continue;
                    }
                    return (j + 1 < whole_end).then_some(j + 1);
                } else {
                    j += 1;
                }
            }
            return None;
        }
        return Some(i);
    }
    // `auth_header` / bare `token` unquoted: skip optional leading quote and
    // optional HTTP auth scheme keyword.
    let bs = bytes[i..whole_end]
        .iter()
        .take_while(|&&b| b == b'\\')
        .count();
    if bytes.get(i + bs) == Some(&b'"') {
        i += bs + 1;
    } else if bytes.get(i) == Some(&b'\'') {
        i += 1;
    }
    if pattern.label == "auth_header" {
        for scheme in ["basic", "bearer", "digest", "token", "apikey"] {
            if view[i..whole_end].len() > scheme.len()
                && view.as_bytes()[i..i + scheme.len()].eq_ignore_ascii_case(scheme.as_bytes())
                && bytes[i + scheme.len()].is_ascii_whitespace()
            {
                i += scheme.len();
                while i < whole_end && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                break;
            }
        }
    }
    if bytes.get(i) == Some(&b'"') {
        i += 1;
    }
    (i < whole_end).then_some(i)
}

/// How [`Sanitizer::strip_controls`] treats a terminal escape sequence. The
/// stored text drops each one whole; [`Sanitizer::scrub`] also matches two
/// other views, because an escape's last byte can be the first character of
/// a credential glued after it (`\x1bPASSWORD=…`, `\x1b[AKIA…`, #3346).
#[derive(Clone, Copy, PartialEq, Eq)]
enum EscapeMode {
    /// Drop the whole sequence (the stored text).
    Whole,
    /// Drop only its control characters, keeping the rest as text.
    ControlsOnly,
    /// Drop the sequence but keep a CSI or two-character escape's final byte.
    KeepFinal,
}

/// The final byte [`EscapeMode::KeepFinal`] keeps from an escape sequence:
/// the last character of a CSI or two-character escape that is not itself a
/// control character. An OSC title's terminator is never one.
fn keep_final_byte(sequence: &str) -> Option<char> {
    if sequence.starts_with("\x1b]") {
        return None;
    }
    sequence
        .chars()
        .next_back()
        .filter(|c| !is_stripped_control(*c))
}

/// C0 and C1 controls except tab, newline and carriage return, DEL, and the
/// bidi overrides that let stored text render as something else.
const fn is_stripped_control(c: char) -> bool {
    matches!(c,
        '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}'
        | '\u{7f}'..='\u{9f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Characters whose only realistic use in captured text is hiding it: the
/// tag block (also used by emoji flag sequences, which [`emoji_tag_run_len`]
/// keeps), the invisible math operators, and a byte-order mark anywhere but
/// the start of the text (`U+2060` replaced it as a zero-width no-break
/// space).
const fn is_hidden_text_char(offset: usize, c: char) -> bool {
    matches!(c, '\u{2061}'..='\u{2064}' | '\u{e0000}'..='\u{e007f}')
        || (c == '\u{feff}' && offset > 0)
}

/// Unicode `Default_Ignorable_Code_Point` (UAX #44, `DerivedCoreProperties`):
/// characters that render as nothing. Matching ignores them; storage keeps
/// them unless [`is_stripped_control`] or [`is_hidden_text_char`] says
/// otherwise.
const fn is_default_ignorable(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
        | '\u{ffa0}' | '\u{fff0}'..='\u{fff8}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// Byte length of the tag characters that close an emoji flag sequence
/// (`U+1F3F4`, tag letters, `U+E007F` cancel tag) at the start of `rest`, or
/// 0 when `rest` does not start with a well-formed run.
fn emoji_tag_run_len(rest: &str) -> usize {
    let mut len = 0;
    for c in rest.chars() {
        match c {
            '\u{e0020}'..='\u{e007e}' => len += c.len_utf8(),
            '\u{e007f}' if len > 0 => return len + c.len_utf8(),
            _ => return 0,
        }
    }
    0
}

/// `text` seen through its transport encoding: every [`is_default_ignorable`]
/// character dropped and every JSON string escape decoded, plus where in
/// `text` each byte of the view came from, so a match found in the view maps
/// back to the bytes it covers. The escapes are the one layer ai-memory adds
/// itself, when an object-shaped tool result is stored as compact JSON;
/// encodings the tool produced (HTML entities, percent-encoding, base64) are
/// content and stay as written.
struct Shadow {
    text: String,
    /// The start in `text` of the character or escape each view byte was
    /// decoded from; its end is re-derived, which halves the view's size.
    origin: Vec<usize>,
}

/// Transport views of `text` built once per snapshot:
/// - `fused` drops `is_default_ignorable` characters and decodes one layer of
///   JSON string escapes, so a secret split by an invisible character or
///   JSON-escaped is redacted whole.
/// - `decoded_only` decodes JSON string escapes while keeping
///   `is_default_ignorable` characters as boundaries. It is built only when
///   `text` both decoded at least one JSON escape and dropped at least one
///   ignorable character — otherwise it is identical to either `fused` or
///   plain `text`. Without it, a JSON string that escapes both an invisible
///   separator and a prefix letter (e.g. `"Bearer …\u200bBearer a\u0069m_…"`)
///   could let the first match swallow the second keyword in `fused` while the
///   plain pass stops at `\`.
struct Shadows {
    fused: Shadow,
    decoded_only: Option<Shadow>,
}

impl Shadows {
    fn of(text: &str) -> Option<Self> {
        if !text.contains(|c: char| c == '\\' || is_default_ignorable(c)) {
            return None;
        }
        let mut fused_text = String::with_capacity(text.len());
        let mut fused_origin = Vec::with_capacity(text.len());
        let mut saw_escape = false;
        let mut dropped_ignorable = false;
        let mut index = 0;
        while let Some(c) = text[index..].chars().next() {
            let (c, len) = match json_escape_at(text.as_bytes(), index) {
                Some(decoded) => {
                    saw_escape = true;
                    decoded
                }
                None => (c, c.len_utf8()),
            };
            if is_default_ignorable(c) {
                dropped_ignorable = true;
            } else {
                fused_text.push(c);
                fused_origin.extend(std::iter::repeat_n(index, c.len_utf8()));
            }
            index += len;
        }
        let decoded_only = (saw_escape && dropped_ignorable).then(|| {
            let mut dec_text = String::with_capacity(text.len());
            let mut dec_origin = Vec::with_capacity(text.len());
            let mut index = 0;
            while let Some(c) = text[index..].chars().next() {
                let (c, len) = json_escape_at(text.as_bytes(), index).unwrap_or((c, c.len_utf8()));
                dec_text.push(c);
                dec_origin.extend(std::iter::repeat_n(index, c.len_utf8()));
                index += len;
            }
            Shadow {
                text: dec_text,
                origin: dec_origin,
            }
        });
        Some(Self {
            fused: Shadow {
                text: fused_text,
                origin: fused_origin,
            },
            decoded_only,
        })
    }
}

impl Shadow {
    /// The span of `text` a view match `start..end` covers: from the first
    /// byte of its first character through the last byte of its last,
    /// invisible characters between them and the escapes they were decoded
    /// from included.
    fn original_span(&self, text: &str, start: usize, end: usize) -> (usize, usize) {
        let from = self.origin.get(start).copied().unwrap_or(text.len());
        let to = match end.checked_sub(1).and_then(|last| self.origin.get(last)) {
            Some(&last) if end > start => last + source_len_at(text, last),
            _ => from,
        };
        (from, to)
    }

    /// Map sorted control-strip boundary offsets in `text` onto their
    /// corresponding UTF-8 char boundaries in `self.text`. Every byte of a
    /// multi-byte character shares one `origin` value, so `partition_point`
    /// always lands on a valid char boundary.
    fn map_boundaries(&self, boundaries: &[usize]) -> Vec<usize> {
        if boundaries.is_empty() {
            return Vec::new();
        }
        let mut mapped = Vec::with_capacity(boundaries.len());
        for &b in boundaries {
            let sb = self.origin.partition_point(|&orig| orig < b);
            if sb > 0 && sb < self.text.len() && mapped.last() != Some(&sb) {
                mapped.push(sb);
            }
        }
        mapped
    }
}

/// The byte length of the escape or character at `text[index..]`, as
/// [`Shadow::of`] consumed it.
fn source_len_at(text: &str, index: usize) -> usize {
    json_escape_at(text.as_bytes(), index).map_or_else(
        || text[index..].chars().next().map_or(0, char::len_utf8),
        |(_, len)| len,
    )
}

/// The character the JSON string escape at `bytes[index..]` stands for and
/// the escape's byte length. Anything else, a lone surrogate included, is
/// text.
fn json_escape_at(bytes: &[u8], index: usize) -> Option<(char, usize)> {
    if bytes.get(index) != Some(&b'\\') {
        return None;
    }
    let decoded = match bytes.get(index + 1)? {
        b'"' => ('"', 2),
        b'\\' => ('\\', 2),
        b'/' => ('/', 2),
        b'b' => ('\u{8}', 2),
        b'f' => ('\u{c}', 2),
        b'n' => ('\n', 2),
        b'r' => ('\r', 2),
        b't' => ('\t', 2),
        b'u' => json_unicode_escape_at(bytes, index)?,
        _ => return None,
    };
    Some(decoded)
}

/// `\uXXXX`, or a `\uXXXX\uXXXX` surrogate pair, at `bytes[index..]`.
fn json_unicode_escape_at(bytes: &[u8], index: usize) -> Option<(char, usize)> {
    let unit = json_hex_unit(bytes, index + 2)?;
    if !(0xD800..=0xDBFF).contains(&unit) {
        return Some((char::from_u32(unit)?, 6));
    }
    if bytes.get(index + 6..index + 8)? != b"\\u" {
        return None;
    }
    let low = json_hex_unit(bytes, index + 8).filter(|low| (0xDC00..=0xDFFF).contains(low))?;
    let code = 0x1_0000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
    Some((char::from_u32(code)?, 12))
}

/// The four hex digits at `bytes[at..]` as a UTF-16 code unit.
fn json_hex_unit(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at + 4)?.iter().try_fold(0, |unit, b| {
        Some((unit << 4) | char::from(*b).to_digit(16)?)
    })
}

/// Disjoint spans sorted by start, answering "which of them overlap this
/// span" in logarithmic time.
struct SortedSpans(Vec<(usize, usize)>);

impl SortedSpans {
    fn new(spans: &[(usize, usize)]) -> Self {
        let mut sorted = spans.to_vec();
        sorted.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(sorted.len());
        for (start, end) in sorted {
            if let Some(last) = merged.last_mut()
                && start < last.1
            {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        Self(merged)
    }

    /// The spans that overlap `span`. One pattern's view matches never
    /// overlap one another, so their ends rise with their starts.
    fn overlapping(&self, (start, end): (usize, usize)) -> &[(usize, usize)] {
        let from = self.0.partition_point(|&(_, e)| e <= start);
        let to = self.0.partition_point(|&(s, _)| s < end);
        self.0.get(from..to).unwrap_or_default()
    }
}

/// Where a value the view cut short at `from` really ends inside a JSON line:
/// at the end of its JSON string, at an escaped quote (the view's own
/// closing quote), or at an escaped line break. An escaped tab stays part of
/// the value, and so does a line break whose continuation is the string's
/// last line and is not a `KEY=value`, `key: value` or `#` comment line
/// (#1974). A longer continuation is ambiguous with the next lines of a
/// printed `.env`, which must survive, so the value stops at its first line
/// break.
fn json_value_end(text: &str, from: usize) -> usize {
    let bytes = text.as_bytes();
    let mut at = from;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'"' => break,
            b'\\' => {
                let next = bytes.get(at + 1).copied();
                if next == Some(b'"') {
                    break;
                }
                let len = source_len_at(text, at).max(1);
                if matches!(next, Some(b'n' | b'r')) {
                    return last_line_end(text, at + len).unwrap_or(at);
                }
                at += len;
            }
            _ => at += text[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    at
}

/// The end of the continuation that starts at `from`, just after an escaped
/// line break, when it is the last line of its JSON string and holds a value
/// rather than a new `.env` line; otherwise `None`.
fn last_line_end(text: &str, mut from: usize) -> Option<usize> {
    if text[from..].starts_with("\\n") {
        from += 2;
    }
    let rest = &text[from..];
    if starts_assignment(rest) || rest.starts_with('#') {
        return None;
    }
    let bytes = text.as_bytes();
    let mut at = from;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'"' => break,
            b'\\' => match bytes.get(at + 1) {
                Some(b'"') => break,
                Some(b'n' | b'r') => return None,
                _ => at += source_len_at(text, at).max(1),
            },
            _ => at += text[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    (at > from).then_some(at)
}

/// Whether `rest` opens with `KEY=value` or `key: value`, an optional
/// `export ` first. The separator must be followed by a value, so base64
/// padding (`...cmQ=`) at the end of a string is no assignment.
fn starts_assignment(rest: &str) -> bool {
    let rest = rest.strip_prefix("export ").unwrap_or(rest);
    let key_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        .count();
    if key_len == 0 || rest.as_bytes()[0].is_ascii_digit() {
        return false;
    }
    let mut after = rest[key_len..].trim_start_matches([' ', '\t']).bytes();
    matches!(after.next(), Some(b'=' | b':'))
        && after
            .next()
            .is_some_and(|b| !matches!(b, b'=' | b'"' | b'\\'))
}

/// Which lines of a text parse as JSON, each line checked once.
struct JsonLines<'a> {
    text: &'a str,
    /// The offset of every `\n`, found on first use.
    breaks: Option<Vec<usize>>,
    checked: std::collections::HashMap<usize, bool>,
}

impl<'a> JsonLines<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            breaks: None,
            checked: std::collections::HashMap::new(),
        }
    }

    /// Whether the line holding byte `at` is a JSON value with an escape in
    /// it, the shape a stringified tool result takes.
    fn contains(&mut self, at: usize) -> bool {
        let text = self.text;
        let breaks = self
            .breaks
            .get_or_insert_with(|| text.match_indices('\n').map(|(i, _)| i).collect());
        let line = breaks.partition_point(|&i| i < at);
        let start = line.checked_sub(1).map_or(0, |prev| breaks[prev] + 1);
        let end = breaks.get(line).copied().unwrap_or(text.len());
        *self.checked.entry(start).or_insert_with(|| {
            let line = text[start..end].trim_end_matches('\r');
            line.contains('\\') && serde_json::from_str::<serde::de::IgnoredAny>(line).is_ok()
        })
    }
}

/// `span` widened so neither end falls between a backslash and the character
/// it escapes, which would leave an invalid escape behind.
fn whole_escapes(text: &str, (mut start, mut end): (usize, usize)) -> (usize, usize) {
    let bytes = text.as_bytes();
    let odd_run_before = |at: usize| {
        bytes[..at]
            .iter()
            .rev()
            .take_while(|&&b| b == b'\\')
            .count()
            % 2
            == 1
    };
    if start > 0 && odd_run_before(start) {
        start -= 1;
    }
    if end > start && end < bytes.len() && odd_run_before(end) {
        end = (end - 1 + source_len_at(text, end - 1)).max(end);
    }
    (start, end)
}

/// `text` with each labeled span replaced by `[REDACTED:<label>]`. Overlapping
/// spans (`next.start < cur.end`) are merged into one, keeping the label of
/// the span with the lowest `pattern_index` in the merged group.
///
/// Any tracked control-strip `boundaries` outside redacted spans are remapped
/// to their new byte offsets in the returned string; positions inside or right
/// against a `[REDACTED:…]` marker are dropped because `[` and `]` already act
/// as non-word boundaries.
/// Which bytes of a scrub's starting text each rewrite redacted, and with
/// which label: lets [`Sanitizer::scrub`] carry the redactions of one view of
/// the input onto another.
struct RedactionTracker {
    /// For each byte of the current text, its offset in the starting text, or
    /// [`RedactionTracker::MARKER`] for a byte of a redaction marker.
    origin: Vec<usize>,
    /// For each byte of the starting text, the label that redacted it.
    label: Vec<Option<&'static str>>,
    /// Distinct monotonic run ID for each replaced span so adjacent redactions
    /// (such as two glued key/value secrets) are checked independently by
    /// [`Sanitizer::view_redaction_holds`].
    run_id: Vec<u32>,
    next_run: u32,
}

impl RedactionTracker {
    const MARKER: usize = usize::MAX;

    fn new(len: usize) -> Self {
        Self {
            origin: (0..len).collect(),
            label: vec![None; len],
            run_id: vec![0; len],
            next_run: 1,
        }
    }

    /// Follow a rewrite that replaced each merged `(start, end, marker_len,
    /// label)` span of the current text.
    fn rewrite(&mut self, merged: &[(usize, usize, usize, &'static str)]) {
        let mut next = Vec::with_capacity(self.origin.len());
        let mut copied = 0;
        for &(start, end, marker_len, label) in merged {
            let id = self.next_run;
            self.next_run = self.next_run.wrapping_add(1).max(1);
            next.extend_from_slice(&self.origin[copied..start]);
            for &at in &self.origin[start..end] {
                if let Some(slot) = self.label.get_mut(at)
                    && slot.is_none()
                {
                    *slot = Some(label);
                    self.run_id[at] = id;
                }
            }
            next.extend(std::iter::repeat_n(Self::MARKER, marker_len));
            copied = end;
        }
        next.extend_from_slice(&self.origin[copied..]);
        self.origin = next;
    }
}

fn redact_labeled_spans(
    text: &str,
    spans: Vec<(usize, usize, usize, &'static str)>,
    boundaries: &mut Vec<usize>,
    earlier_cuts: Option<&mut Vec<(usize, usize)>>,
    tracker: Option<&mut RedactionTracker>,
) -> String {
    let mut merged = Vec::new();
    let mut spans: Vec<_> = spans
        .into_iter()
        .map(|(start, end, pattern_index, label)| {
            let (start, end) = whole_escapes(text, (start, end));
            (start, end, pattern_index, label)
        })
        .collect();
    spans.sort_unstable_by_key(|&(start, end, pattern_index, _)| (start, end, pattern_index));
    let mut out = String::with_capacity(text.len());
    let mut next_boundaries = if boundaries.is_empty() {
        Vec::new()
    } else {
        Vec::with_capacity(boundaries.len())
    };
    let mut b_idx = 0;
    let mut copied = 0;
    let mut spans = spans.into_iter().peekable();
    while let Some((start, mut end, mut best_idx, mut label)) = spans.next() {
        while let Some(&(next_start, next_end, next_idx, next_label)) = spans.peek() {
            if next_start >= end {
                break;
            }
            end = end.max(next_end);
            if next_idx < best_idx {
                best_idx = next_idx;
                label = next_label;
            }
            spans.next();
        }
        debug!(label, "sanitize: redacted match");
        while b_idx < boundaries.len() && boundaries[b_idx] < start {
            let b = boundaries[b_idx];
            if b > copied {
                next_boundaries.push(out.len() + (b - copied));
            }
            b_idx += 1;
        }
        while b_idx < boundaries.len() && boundaries[b_idx] <= end {
            b_idx += 1;
        }
        out.push_str(&text[copied..start]);
        let marker_start = out.len();
        out.push_str("[REDACTED:");
        out.push_str(label);
        out.push(']');
        merged.push((start, end, out.len() - marker_start, label));
        copied = end;
    }
    while b_idx < boundaries.len() {
        let b = boundaries[b_idx];
        if b > copied && b < text.len() {
            next_boundaries.push(out.len() + (b - copied));
        }
        b_idx += 1;
    }
    out.push_str(&text[copied..]);
    if !boundaries.is_empty() {
        *boundaries = next_boundaries;
    }
    if let Some(cuts) = earlier_cuts {
        remap_earlier_cuts(cuts, &merged, out.len());
    }
    if let Some(tracker) = tracker {
        tracker.rewrite(&merged);
    }
    out
}

/// Remap pending earlier-rule cut offsets across a rewrite. Unlike ordinary
/// control-strip `boundaries`, a cut sitting right at a redacted span's `end`
/// is kept and mapped directly after the inserted marker so the earlier rule
/// still redacts the glued second key.
fn remap_earlier_cuts(
    cuts: &mut Vec<(usize, usize)>,
    merged: &[(usize, usize, usize, &'static str)],
    out_len: usize,
) {
    if cuts.is_empty() {
        return;
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut remapped = Vec::with_capacity(cuts.len());
    let mut next = 0;
    let mut shift: isize = 0;
    for &(k, pat_idx) in cuts.iter() {
        while let Some(&(start, end, marker_len, _)) = merged.get(next) {
            if end > k {
                break;
            }
            shift += marker_len as isize - (end - start) as isize;
            next += 1;
        }
        if merged.get(next).is_some_and(|&(start, ..)| start < k) {
            continue;
        }
        if let Ok(at) = usize::try_from(k as isize + shift)
            && at < out_len
        {
            remapped.push((at, pat_idx));
        }
    }
    remapped.sort_unstable();
    remapped.dedup();
    *cuts = remapped;
}

/// Replace each run of `text` bytes that `missed` labels (one entry per byte)
/// with a `[REDACTED:<label>]` marker named by the run's first label.
fn redact_missed_bytes(text: &str, missed: &[Option<&'static str>]) -> String {
    if missed.iter().all(Option::is_none) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while at < text.len() {
        let Some(label) = missed.get(at).copied().flatten() else {
            at += 1;
            continue;
        };
        let mut end = at;
        while end < text.len() && missed.get(end).copied().flatten().is_some() {
            end += 1;
        }
        // Redacted bytes come in whole characters; widen defensively anyway.
        let start = text.floor_char_boundary(at);
        let end = text.ceil_char_boundary(end);
        out.push_str(&text[copied..start]);
        out.push_str("[REDACTED:");
        out.push_str(label);
        out.push(']');
        copied = end;
        at = end;
    }
    out.push_str(&text[copied..]);
    out
}

/// Whether `c` could glue with an adjacent token character and suppress a
/// `\b`, `[^A-Za-z]` or `[^A-Za-z0-9_-]` rule anchor once a stripped control
/// character between them is removed.
fn is_boundary_gluing_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '_' | '-')
        || (!c.is_ascii() && !c.is_whitespace() && !is_default_ignorable(c))
}

/// Whether removing a character at `pos` in `text` glued two boundary-sensitive
/// characters together: word/token characters on both sides, a quote before a
/// token character (which can hide a quoted `password` closing delimiter), or
/// a JSON escape (`\uXXXX`) after a token character.
fn glues_boundary(text: &str, pos: usize) -> bool {
    let Some(prev) = text[..pos].chars().next_back() else {
        return false;
    };
    let Some(next) = text[pos..].chars().next() else {
        return false;
    };
    (is_boundary_gluing_char(prev) || matches!(prev, '"' | '\''))
        && (is_boundary_gluing_char(next) || next == '\\')
}

/// Byte offset immediately after the character starting at `at`, or `s.len()`.
fn next_char_boundary(s: &str, at: usize) -> usize {
    s[at..]
        .chars()
        .next()
        .map_or(s.len(), |c| at + c.len_utf8())
}

/// Byte offset of the character immediately preceding `at`, or `0`.
fn prev_char_boundary(s: &str, at: usize) -> usize {
    s[..at].chars().next_back().map_or(0, |c| at - c.len_utf8())
}

/// How a stripped control character or ANSI escape can break a pattern's
/// anchors, guiding O(N) boundary-slice matching without injecting synthetic
/// characters into the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoundaryMode {
    /// Unanchored or punctuation-anchored: stripping cannot block matching.
    None,
    /// Left-anchored rule with a literal/fixed prefix (`sk-`, `hf_`, `SG.`,
    /// `hvs.`, `dapi`, `curl`, `--password`, bare `token`, `secret_key_base`,
    /// `.netrc`'s `machine`, npm's `_auth`, or operator `extra_patterns`).
    LeftAnchored,
    /// Case-insensitive `\b[A-Za-z0-9_-]*…` rule (`auth_header`) that only
    /// loses `\b` when a non-ASCII word character sits right before the ASCII
    /// identifier run.
    AsciiRunStart,
    /// Case-insensitive `\b[A-Z][A-Z0-9_]*_…` rule (generic `env_secret`) that
    /// loses `\b` whenever a digit, `_` or non-ASCII word character sits
    /// directly before the key name.
    AlphaEnvKey,
    /// Case-sensitive `\b[A-Z][A-Z0-9_]*_…` or `\bSECRET` rule (`*_KEY_ID`,
    /// `*_PASS`/`*_PWD`, `SECRET`) that loses `\b` after a glued prefix word.
    UppercaseEnvKey,
    /// Bounded token with both leading and trailing `\b` (`aws_key`,
    /// `telegram_token`).
    WordBounded,
    /// Quoted `password` rule whose closing delimiter check can be broken by a
    /// word glued immediately after the closing quote.
    RightQuoteDelimited,
    /// Truncated `private_key` block whose right boundary expects line end or
    /// punctuation.
    RightLineEnd,
    /// Operator `extra_patterns` entry split into its leading assertions and
    /// an assertion-free remainder ([`SplitPattern`]), so one forward search
    /// answers every boundary up to the next match.
    SplitLead,
}

/// An operator pattern taken apart for the control-boundary pass: the leading
/// look-around assertions (the only part a stripped control character can
/// change, because they look at the character before the match) and the rest,
/// which starts with no assertion and so matches at a position exactly when it
/// matches the text from that position on.
struct SplitPattern {
    /// `\A(?:<leading assertions>)`, checked on the slice from a boundary.
    /// `None` when the pattern starts with no assertion.
    lead: Option<Regex>,
    /// The remainder, searched unanchored from a boundary.
    rest: Regex,
    /// `\A(?:<remainder>)`, for a boundary inside a match `rest` already found.
    rest_anchored: Regex,
}

/// Whether `hir` can evaluate a look-around assertion before it consumes a
/// character, where the assertion would look at the character before the
/// match. Conservative: `true` whenever unsure. Not
/// `Properties::look_set_prefix_any`, which stops at the first child that can
/// consume anything and so misses the `\b` in `x?\bkey`.
fn may_assert_before_consuming(hir: &regex_syntax::hir::Hir) -> bool {
    use regex_syntax::hir::HirKind;
    match hir.kind() {
        HirKind::Empty | HirKind::Literal(_) | HirKind::Class(_) => false,
        HirKind::Look(_) => true,
        HirKind::Repetition(rep) => may_assert_before_consuming(&rep.sub),
        HirKind::Capture(cap) => may_assert_before_consuming(&cap.sub),
        HirKind::Alternation(alts) => alts.iter().any(may_assert_before_consuming),
        HirKind::Concat(parts) => {
            for part in parts {
                if may_assert_before_consuming(part) {
                    return true;
                }
                if part.properties().minimum_len().is_some_and(|len| len > 0) {
                    return false;
                }
            }
            false
        }
    }
}

/// Split an operator pattern for [`BoundaryMode::SplitLead`]. `None` keeps
/// [`BoundaryMode::LeftAnchored`]: a pattern that does not parse, or whose
/// assertions are not all at the very front (`(\bkey)`, `\ba|\bb`, `x?\bkey`).
fn split_custom_pattern(raw_pattern: &str) -> Option<SplitPattern> {
    use regex_syntax::hir::{Hir, HirKind};
    let hir = regex_syntax::parse(raw_pattern).ok()?;
    let (lead, rest): (Vec<Hir>, Hir) = if !may_assert_before_consuming(&hir) {
        (Vec::new(), hir)
    } else {
        let HirKind::Concat(parts) = hir.kind() else {
            return None;
        };
        let split = parts
            .iter()
            .position(|part| !matches!(part.kind(), HirKind::Look(_)))?;
        let rest = Hir::concat(parts[split..].to_vec());
        if may_assert_before_consuming(&rest) {
            return None;
        }
        (parts[..split].to_vec(), rest)
    };
    let lead = if lead.is_empty() {
        None
    } else {
        Some(Regex::new(&format!(r"\A(?:{})", Hir::concat(lead))).ok()?)
    };
    Some(SplitPattern {
        lead,
        rest: Regex::new(&rest.to_string()).ok()?,
        rest_anchored: Regex::new(&format!(r"\A(?:{rest})")).ok()?,
    })
}

fn classify_boundary_mode(raw_pattern: &str, label: &str, is_custom: bool) -> BoundaryMode {
    if is_custom {
        return BoundaryMode::LeftAnchored;
    }
    match label {
        "private_key" if raw_pattern.contains("(?P<secret>") => BoundaryMode::RightLineEnd,
        "aws_key" | "telegram_token" => BoundaryMode::WordBounded,
        "api_key" | "stripe_key" | "huggingface_token" | "sendgrid_key" | "vault_token"
        | "databricks_token" | "cli_password" => BoundaryMode::LeftAnchored,
        "password" if raw_pattern.ends_with("|$)") => BoundaryMode::RightQuoteDelimited,
        // `.netrc` and npm's `_auth=` start at a fixed word, and either can sit
        // right after a stripped character that joins it to the word before.
        "password" if raw_pattern.contains(r"\bmachine") => BoundaryMode::LeftAnchored,
        "auth_header" if raw_pattern.contains("(?i:_auth)") => BoundaryMode::LeftAnchored,
        "auth_header" if raw_pattern.contains("(?P<secret>token") => BoundaryMode::LeftAnchored,
        "auth_header" => BoundaryMode::AsciiRunStart,
        "env_secret" if raw_pattern.starts_with(r"(?i)\bsecret_key_base") => {
            BoundaryMode::LeftAnchored
        }
        "env_secret" if raw_pattern.starts_with(r"(?i)\b[A-Z]") => BoundaryMode::AlphaEnvKey,
        "env_secret" if raw_pattern.starts_with(r"\b") => BoundaryMode::UppercaseEnvKey,
        _ => BoundaryMode::None,
    }
}

/// Whether `slice` starts with the key/value delimiter accepted by `env_secret`
/// and `auth_header` rules (optional quote/backslash, whitespace, `=>`, `=` or
/// `:`).
fn starts_with_key_delimiter(slice: &str) -> bool {
    let bytes = slice.as_bytes();
    let mut i = 0;
    while matches!(bytes.get(i), Some(b'\\')) {
        i += 1;
    }
    if matches!(bytes.get(i), Some(b'"' | b'\'')) {
        i += 1;
    }
    while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        i += 1;
    }
    matches!(bytes.get(i), Some(b'=' | b':'))
}

enum SliceMatch {
    None,
    Matched {
        start: usize,
        end: usize,
        whole_end: usize,
        value_start: Option<usize>,
    },
    Exempt {
        whole_end: usize,
    },
}

/// If `slice` begins with `6..=10` ASCII digits followed immediately by `:`,
/// return the byte offset of `:`. Rejects non-Telegram digit runs in O(1).
fn telegram_colon_offset(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut digits = 0;
    while digits < 10 && bytes.get(digits).is_some_and(u8::is_ascii_digit) {
        digits += 1;
    }
    ((6..=10).contains(&digits) && bytes.get(digits) == Some(&b':')).then_some(digits)
}

/// End of the current shell command starting at `from`, matching the command
/// separators (`\r`, `\n`, `;`, `|`, `&&`, `&` before whitespace) of the
/// `curl -u` rule.
fn curl_command_end(view: &str, from: usize) -> usize {
    let bytes = view.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' | b'\n' | b';' | b'|' => return i,
            b'&' if bytes
                .get(i + 1)
                .is_none_or(|&next| next == b'&' || next.is_ascii_whitespace()) =>
            {
                return i;
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

/// Whether `view[..end]` ends with a single-line base64 body candidate
/// (`\n` or `\\n`, optional horizontal whitespace, 16+ base64 chars, optional
/// horizontal whitespace), matching the truncated `private_key` rule's body
/// line requirement without rescanning non-PEM lines.
fn ends_with_pem_body_line(view: &str, end: usize) -> bool {
    let bytes = view.as_bytes();
    let mut i = end;
    while i > 0 && matches!(bytes[i - 1], b' ' | b'\t') {
        i -= 1;
    }
    let b64_end = i;
    while i > 0
        && (bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'+' | b'/' | b'='))
    {
        i -= 1;
    }
    if b64_end - i < 16 {
        return false;
    }
    while i > 0 && matches!(bytes[i - 1], b' ' | b'\t') {
        i -= 1;
    }
    (i > 0 && bytes[i - 1] == b'\n') || (i >= 2 && &bytes[i - 2..i] == b"\\n")
}

/// Find the bounded slice start on the current line for a closing quote at
/// `b - 1`: walks back to the preceding `quote` on the same line and includes
/// up to 48 bytes before it for the `password`/`passphrase` key and separator.
/// Guarantees O(N) total work even with thousands of quotes on one line.
fn quoted_password_window_start(view: &str, line_start: usize, b: usize, quote: u8) -> usize {
    const KEY_WINDOW: usize = 48;
    let bytes = view.as_bytes();
    let mut i = b.saturating_sub(1);
    while i > line_start {
        i -= 1;
        if bytes[i] == quote {
            return view.floor_char_boundary(i.saturating_sub(KEY_WINDOW).max(line_start));
        }
    }
    line_start
}

/// Exclusive end index of Tier 1 (private key blocks) in [`BUILTIN_PATTERNS`].
const PRIVATE_KEY_TIER_END: usize = 2;

/// Exclusive end index of Tier 2 (credential/token rules: `bearer_token`
/// through `url_credentials`, stopping before the first `password` rule) in
/// [`BUILTIN_PATTERNS`].
const CREDENTIAL_TIER_END: usize = 42;

/// The label of the rules that match a credential's filesystem location
/// rather than a secret; [`Sanitizer::path_carries_credential`] skips them.
const CREDENTIAL_PATH_LABEL: &str = "credential_path";

/// The label of ai-memory's own key rule (`aim_`/`ams_`/`amk_`), the only
/// unanchored rule that requires a token boundary in page paths so ordinary
/// snake_case names such as `claim_handoff_…` or `teams_should_…` stay
/// admitted.
const AI_MEMORY_KEY_LABEL: &str = "ai_memory_key";

/// Maximum byte overlap a lowercase word-slug match in Tier 2 can share with
/// the prefix + left anchor of a following real credential (e.g. `ghp` before
/// `_`, `-hvs` before `.`, `whsec` before `_`, `bedrock` before `-`). Strictly
/// smaller than the shortest Tier-2 token match (15 bytes) so rewinding by at
/// most this window guarantees linear progress.
const SLUG_OVERLAP_BACKTRACK: usize = 12;

/// Tier 2 rules whose match is a value someone chose (a password, a URL that
/// embeds one) rather than an issued token, so lowercase words are no sign of
/// a name there.
const CHOSEN_SECRET_LABELS: &[&str] = &[
    "cli_password",
    "url_credentials",
    "url_signature",
    "webhook_url",
];

/// Whether `matched` is only lowercase ASCII letters, `-`, `_` and `.`: a word
/// slug, not an issued token, which carries digits or capitals.
fn is_word_slug(matched: &str) -> bool {
    matched
        .chars()
        .all(|c| c.is_ascii_lowercase() || matches!(c, '-' | '_' | '.'))
}

/// The space between two `.netrc` tokens. An entry can span lines, and captured
/// text puts a diff marker or a line number before each one.
macro_rules! netrc_gap {
    () => {
        r"(?:\s|\n[ \t]*(?:[+-]|[0-9]+(?:\t|→|:))|\n(?:[+-]|[ \t]*[0-9]+(?:\t|→|:))?[ \t]*#[^\r\n]*)+"
    };
}

macro_rules! netrc_word {
    () => {
        r#"[^\s"\\]+"#
    };
}

/// `machine <host>`, where the host has a dot or a port, or is `localhost`.
macro_rules! netrc_host {
    () => {
        concat!(
            r"\bmachine",
            netrc_gap!(),
            r#"(?:localhost|[^\s"\\]*[.:][^\s"\\]*)"#
        )
    };
}

/// `login <user>`, with the optional `account <name>`.
macro_rules! netrc_login {
    () => {
        concat!(
            netrc_gap!(),
            "login",
            netrc_gap!(),
            netrc_word!(),
            "(?:",
            netrc_gap!(),
            "account",
            netrc_gap!(),
            netrc_word!(),
            ")?"
        )
    };
}

/// A `.netrc` password. A quote or backslash inside it belongs to it, unless it
/// ends a JSON string or is an escaped line break.
macro_rules! netrc_password {
    () => {
        r#"(?:"(?:[^"\\\r\n]|\\.)+"|\\+"[^"\\\r\n]+\\+"|(?:[^\s"\\]|\\*"[A-Za-z0-9]|\\+[^nrt"\\\s])+)"#
    };
}

/// The first three characters of a base64 group that holds ASCII text. A word
/// such as `userOnly` decodes to other bytes.
macro_rules! base64_ascii {
    () => {
        "[I-Za-f][A-HQ-Xg-nw-z0-3][ABEFIJMNQRUVYZcdghklopstwx014589]"
    };
}

/// The value half of the `env_secret` rules.
///
/// A quoted value ends at its closing quote, escapes inside it included:
/// compact JSON and Python/Node dicts have no whitespace for `\S+` to stop at,
/// so it would redact the rest of the stored result, while a quoted value with
/// spaces would leak everything after the first one. Text glued to the closing
/// quote (`"abc"tail`, shell concatenation) stays part of the value; a
/// delimiter after the quote ends it.
///
/// The single-quoted branch also joins `'\''` and `'"'"'`, the two ways a shell
/// puts a quote inside single quotes. Both arrive with more backslashes the
/// deeper the command sits in JSON strings, hence `\\+` and `\\*`. A `"` after
/// the closing quote is glued text only when more text follows it: before a
/// delimiter it closes the JSON string around the assignment and must survive.
macro_rules! env_secret_value {
    () => {
        concat!(
            r#"(?:\\*"(?:[^"\\\r\n]|\\.)+(?:"[^\s"\\,;}\]]+)*"#,
            r#"|'(?:[^'\\\r\n]|\\.|'\\+''|'\\*"'\\*"')+"#,
            r#"(?:'(?:[^\s'"\\,;}\]]|\\+[^\w\s"\\,;}\]]|\\*"[^\s"\\,;:)}\]])+)*"#,
            r#"|\S+)"#
        )
    };
}

/// Whether the `value` group of a password rule holds no password: a boolean or
/// null, a variable or placeholder, a type, an environment lookup, or the
/// directory under a `pwd` key. `key` is the match up to the value.
///
/// The `regex` crate has no lookahead, so the rules match and this rejects.
fn is_placeholder_value(key: &str, raw: &str) -> bool {
    let value = raw
        .trim_start_matches(['\\', '"', '\''])
        .trim_end_matches(['\\', '"', '\'', ',', ';']);
    const WORDS: [&str; 11] = [
        "true",
        "false",
        "yes",
        "no",
        "null",
        "none",
        "nil",
        "str",
        "string",
        "secretstring",
        "securestring",
    ];
    const PREFIXES: [&str; 5] = ["Option<", "&str", "process.env", "os.environ", "os.getenv"];
    if value.is_empty()
        || value.starts_with(['$', '<', '{', '[', '%'])
        || value.chars().all(|c| matches!(c, '*' | '.' | '…'))
        || WORDS.iter().any(|word| value.eq_ignore_ascii_case(word))
        || PREFIXES.iter().any(|prefix| value.starts_with(prefix))
    {
        return true;
    }
    let is_path = value.starts_with(['/', '~', '.'])
        || matches!(value.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic());
    (is_path && key.to_ascii_lowercase().contains("pwd")) || is_pass_call(key, raw)
}

/// Whether an unquoted `*_PASS`/`*_PWD` value is a function call
/// (`SHADOW_PASS = createPass(gl)`, `FIRST_PASS = auto()`): code, not a
/// credential. Scoped to that rule's key, so a password rule elsewhere still
/// redacts a value with parentheses.
fn is_pass_call(key: &str, raw: &str) -> bool {
    let key = key.trim_end_matches([' ', '\t', '=', '>', ':', '"', '\'', '\\']);
    let value = raw.trim_end_matches([',', ';']);
    (key.ends_with("_PASS") || key.ends_with("_PWD"))
        && value.ends_with(')')
        && value.split_once('(').is_some_and(|(callee, _)| {
            callee.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && callee
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':'))
        })
}

/// Compile-time list of redaction patterns. Order is intentional:
/// more-specific patterns first. False positives are acceptable —
/// better to redact a stray hash than to leak a credential.
const BUILTIN_PATTERNS: &[(&str, &str)] = &[
    // Private keys run first, while their base64 body lines are still intact
    // for the token rules below to leave alone.
    //
    // A complete PEM or PGP armor block (`… PRIVATE KEY BLOCK-----` is the PGP
    // form) — multi-line, lazy match.
    (
        r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----.*?-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----",
        "private_key",
    ),
    // A block with no end line: the head of a key file, or a tool result cut
    // short before the hook saw it. It needs at least one key-body line (16+
    // base64 characters filling the rest of the line) after the header,
    // optionally behind armor headers (`Proc-Type:`, `Version:`, …) and blank
    // lines, so prose that only names the header keeps it. Lines break on a
    // real newline or a JSON-escaped one. The line end after the last body
    // line sits outside the `secret` group: it has to be there, but it is not
    // redacted.
    (
        r#"(?P<secret>-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----(?:(?:\r?\n|(?:\\r)?\\n)[ \t]*(?:(?:Proc-Type|DEK-Info|Version|Comment|Hash):[^\r\n\\]*)?)*?(?:(?:\r?\n|(?:\\r)?\\n)[ \t]*[A-Za-z0-9+/=]{16,}[ \t]*)+)(?:\r?(?m:$)|["'\\…]|\.\.\.)"#,
        "private_key",
    ),
    // Bearer-style tokens.
    (r#"(?i)bearer\s+[A-Za-z0-9._\-+/=]{16,}"#, "bearer_token"),
    // Vendor-prefixed API keys. A letter right before the prefix means it
    // ends a word (`task-…`, `disk-…`), so that is the one place a match may
    // not start; only the `secret` group is redacted. A plain `\b` would also
    // skip a key glued to `_`, a digit, a CJK character or a percent escape
    // (`?key%3Dsk-…`), all of which a real key can follow.
    (
        r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>sk-[A-Za-z0-9_\-]{16,})",
        "api_key",
    ),
    // Stripe secret *and* restricted keys. `rk_live_` is scoped rather than
    // full-access, but the scope is operator-chosen and routinely includes
    // charges/refunds — not meaningfully safer than `sk_live_`. Anchored like
    // `api_key` above, so `task_live_…` and `network_live_…` stay intact.
    (
        r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>(?:sk|rk)_live_[A-Za-z0-9_\-]{16,})",
        "stripe_key",
    ),
    // Every GitHub token prefix, not only personal-access: `gho_` (OAuth —
    // what `gh auth login` stores on disk), `ghu_` (user-to-server),
    // `ghs_` (server-to-server / Actions), `ghr_` (refresh).
    (r"gh[pousr]_[A-Za-z0-9]{20,}", "github_token"),
    (r"github_pat_[A-Za-z0-9_]{20,}", "github_token"),
    // A short-term Amazon Bedrock API key: `bedrock-api-key-` and a base64
    // presigned URL (https://github.com/aws/aws-bedrock-token-generator-python,
    // "Token Format"). Long-term keys have no documented shape and are caught
    // by the `AWS_BEARER_TOKEN_BEDROCK` assignment rule.
    (
        r"bedrock-api-key-[A-Za-z0-9+/=]{32,}(?:&Version=[0-9]+)?",
        "bedrock_key",
    ),
    // GitLab's token prefixes, from
    // <https://docs.gitlab.com/security/tokens/#token-prefixes>: `glpat-` for
    // personal, project, group and impersonation tokens, then deploy
    // (`gldt-`), runner (`glrt-`, `glrtr-`), CI/CD job (`glcbt-`), trigger
    // (`glptt-`), feed (`glft-`), agent for Kubernetes (`glagent-`), workspace
    // (`glwt-`), OAuth application secret (`gloas-`), SCIM (`glsoat-`) and
    // feature flag client (`glffct-`) tokens. GitLab 17.4+ routable tokens
    // append dot-delimited routing/version/CRC segments (`…-<body>.01.<tail>`);
    // requiring at least one token character after each `.` redacts the full
    // routable token while leaving a sentence-ending period intact. The
    // incoming mail prefix `glimt-` is left out: `glimt` is also a Danish and
    // Norwegian word, and a slug such as `bodo-glimt-…` would lose its text
    // for good.
    (
        r"gl(?:pat|dt|rtr?|cbt|ptt|ft|agent|wt|oas|soat|ffct)-[0-9A-Za-z_\-]{20,}(?:\.[0-9A-Za-z_\-]+)*",
        "gitlab_token",
    ),
    // Package registry tokens, which can publish a release. npm adopted
    // GitHub's token format in 2021: `npm_` and base62 characters ending in a
    // CRC32 checksum
    // (<https://github.blog/changelog/2021-09-23-npm-has-a-new-access-token-format/>).
    // PyPI prefixes `pypi-` to a base64url macaroon in format version 2 whose
    // first field is its location, so every token starts `pypi-AgE`
    // (`create_macaroon` in
    // <https://github.com/pypi/warehouse/blob/main/warehouse/macaroons/services.py>).
    // That anchor keeps hyphenated names such as `pypi-publish` intact.
    (r"npm_[A-Za-z0-9]{36,}", "npm_token"),
    (r"pypi-AgE[A-Za-z0-9_\-]{50,}", "pypi_token"),
    // ai-memory's own keys: native DB-user (`aim_`), web-session (`ams_`), and
    // external mcp-auth (`amk_`). Each is the prefix plus a 256-bit base64url
    // secret (43 characters); the 40-character floor keeps snake_case
    // identifiers that start with one of the prefixes intact. Deliberately
    // left-unanchored: `strip_control` runs before matching and can glue a
    // word, or the visible tail of a removed ANSI sequence (`…[32m`), straight
    // onto the prefix, where a `\b` or non-letter anchor would then miss the
    // key. The distinctive prefix plus a 40-character base64url tail makes a
    // false positive on real text negligible — unlike the AWS rule below,
    // whose `AKIA`/`ASIA` prefix is ordinary uppercase text.
    (r"(?:aim|ams|amk)_[A-Za-z0-9_-]{40,}", "ai_memory_key"),
    // AWS access-key IDs: long-lived (AKIA) and STS temporary (ASIA).
    //
    // Anchored to the exact published format — a 4-character prefix plus
    // sixteen more, twenty in total — rather than an open `{12,}` tail.
    // `ASIA` is also an English word, and an open tail redacted ordinary
    // uppercase text: `ASIAPACIFICREGION` and `ASIAEAST1CLUSTER` were both
    // destroyed. That is worse than it sounds here, because the strip runs
    // BEFORE storage and is irreversible: the observation loses the text with
    // no error and no way to recover it. The word boundaries keep a real key
    // from being missed when it sits inside punctuation.
    //
    // The left anchor also accepts a percent-encoded byte (`?key=%20AKIA…`),
    // like the `sk-`/Stripe rules, so a key glued to an escape survives the
    // strip. When a stripped control character or ANSI escape sat before or
    // after `AKIA`, boundary-slice matching preserves that separation while an
    // ordinary adjacent letter (`FOOAKIA…`) stays unmatched so uppercase text
    // is never destroyed.
    (
        r"(?:\b|%[0-9A-Fa-f]{2})(?P<secret>(?:AKIA|ASIA)[0-9A-Z]{16})\b",
        "aws_key",
    ),
    // Naked Google / Gemini API keys (legacy standard-key shape).
    (r"AIza[A-Za-z0-9_\-]{30,}", "google_api_key"),
    // Gemini authorization ("auth") keys. AI Studio has issued these instead
    // of `AIza…` keys since 2026-05-28: `AQ.Ab` followed by a base64url tail
    // (48 characters on a key issued 2026-10). The `.Ab` anchor keeps
    // ordinary text such as "AQ.A" headings or `AQ.` abbreviations intact;
    // the open tail floor matches the AIza rule's.
    (r"AQ\.Ab[A-Za-z0-9_\-]{30,}", "google_api_key"),
    // Google OAuth refresh tokens. Longer-lived than the AIza keys above:
    // they mint fresh access tokens until explicitly revoked, so a leaked
    // one outlives the session it came from.
    (r"1//[0-9A-Za-z_\-]{20,}", "google_oauth"),
    // Meta / Facebook Graph API access tokens (ad accounts, pages,
    // business management).
    (r"EAA[A-Za-z0-9]{20,}", "meta_token"),
    // Telegram bot tokens: <bot-id>:<secret>. Grants full control of the bot,
    // including reading every message it can see. Two branches on purpose:
    //  - `AA…` is the shape every issued token has taken, left open-ended so a
    //    future length change cannot silently retire the rule.
    //  - the second branch matches the shape Telegram's own docs publish
    //    (`123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11` — 6-digit id, no `AA`),
    //    length-anchored because without the `AA` anchor a bare `\d+:[\w-]+`
    //    also matches timestamps, ratios, `host:port` maps, SRT cues and
    //    `<short-sha>:<hex>` pairs.
    // Thanks to @tahazarif10 for spotting that the documented example fell
    // outside the original `\d{8,10}:AA…` form.
    (
        r"\b\d{6,10}:(?:AA[A-Za-z0-9_\-]{30,}|[A-Za-z0-9_\-]{34,35})\b",
        "telegram_token",
    ),
    // GoHighLevel Private Integration Tokens. The `pit-` prefix is what the
    // vendor documents (their MCP guide shows `Bearer pit-your-token`); the
    // tail is NOT documented anywhere, and every token observed in the wild
    // carries a UUID. Anchoring on the UUID shape rather than a permissive
    // tail is deliberate: `pit-` is also an English fragment, so
    // `pit-[A-Za-z0-9\-]{20,}` would redact "pit-stop-strategy-analysis".
    // These tokens do not expire until manually revoked.
    (
        r"pit-[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}",
        "ghl_token",
    ),
    // Slack tokens (bot/user/admin/app-level/refresh).
    (r"xox[abprs]-[A-Za-z0-9\-]{10,}", "slack_token"),
    (r"xapp-[A-Za-z0-9\-]{10,}", "slack_token"),
    // JWTs (three base64url segments separated by dots).
    (
        r"eyJ[A-Za-z0-9_\-]{16,}\.[A-Za-z0-9_\-]{16,}\.[A-Za-z0-9_\-]{16,}",
        "jwt",
    ),
    // A base64 JSON object with no dots: Cloudflare tunnel tokens
    // (`cloudflared service install eyJ…` is how the dashboard hands one out)
    // and other opaque `{"…` blobs the JWT rule's three segments miss. `eyJ` is
    // only base64 for `{"`, so the 40-character floor is what separates a
    // credential from a short encoded fragment; config that long is pasted as
    // JSON, not base64.
    (r"eyJ[A-Za-z0-9_\-+/]{40,}={0,2}", "base64_json_token"),
    // Hugging Face user access tokens.
    // <https://huggingface.co/docs/hub/security-tokens>
    (
        r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>hf_[A-Za-z0-9]{30,})",
        "huggingface_token",
    ),
    // Webhook signing secrets, `whsec_` and base64: Stripe's, and the Standard
    // Webhooks form other vendors use.
    // <https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md>
    (r"whsec_[A-Za-z0-9+/=]{24,}", "webhook_secret"),
    // Stripe test-mode keys. The tail takes no `_`, unlike the live rule's:
    // `sk_test_…` is also how a test helper is named.
    // <https://docs.stripe.com/keys>
    (
        r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>(?:sk|rk)_test_[A-Za-z0-9]{16,})",
        "stripe_key",
    ),
    // SendGrid API keys: `SG.`, a 22-character id and a 43-character secret.
    (
        r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>SG\.[A-Za-z0-9_\-]{16,}\.[A-Za-z0-9_\-]{32,})",
        "sendgrid_key",
    ),
    // HashiCorp Vault service, batch and recovery tokens.
    // <https://developer.hashicorp.com/vault/docs/concepts/tokens#token-prefixes>
    (
        r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>hv[sbr]\.[A-Za-z0-9_\-]{24,})",
        "vault_token",
    ),
    // DigitalOcean personal, OAuth and refresh tokens.
    (r"do[opr]_v1_[a-f0-9]{64}", "digitalocean_token"),
    // Databricks personal access tokens.
    (
        r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>dapi[a-f0-9]{32}(?:-[0-9]+)?)",
        "databricks_token",
    ),
    // Google OAuth access tokens (service accounts get the dotted `ya29.c.…`
    // form) and OAuth client secrets.
    (
        r"ya29\.(?:[A-Za-z0-9]{1,4}\.)*[A-Za-z0-9_\-]{20,}(?:\.+[A-Za-z0-9_\-]+)*",
        "google_oauth",
    ),
    (r"GOCSPX-[A-Za-z0-9_\-]{20,}", "google_oauth"),
    // Shopify admin, custom-app, private-app, shared-secret and user tokens.
    (r"shp(?:at|ca|pa|ss|ua)_[0-9a-fA-F]{32}", "shopify_token"),
    // Atlassian account API tokens.
    (r"ATATT3[A-Za-z0-9_=\-]{20,}", "atlassian_token"),
    // age identities, a Bech32 private key.
    // <https://github.com/C2SP/C2SP/blob/main/age.md>
    (r"AGE-SECRET-KEY-1[0-9A-Z]{40,}", "age_key"),
    // Webhook URLs, where whoever has the URL can post.
    // <https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks>
    // <https://docs.discord.com/developers/resources/webhook>
    (
        r"(?:https?://)?hooks\.slack(?:-gov)?\.com/(?:services|workflows|triggers)/[A-Za-z0-9+/_\-]{20,}",
        "webhook_url",
    ),
    (
        r"(?:https?://)?(?:[a-z]+\.)?discord(?:app)?\.com/api/(?:v[0-9]+/)?webhooks/[0-9]{17,20}/[A-Za-z0-9_\-]{40,}",
        "webhook_url",
    ),
    // The signature of a presigned URL: Azure SAS, S3, Google Cloud Storage and
    // CloudFront. Only the value goes, so the resource and expiry stay readable.
    // <https://learn.microsoft.com/en-us/rest/api/storageservices/create-service-sas>
    (
        r"(?i)[?&;](?:sig|signature|x-(?:amz|goog)-signature)=(?P<secret>[A-Za-z0-9%+/=_~\-]{24,})",
        "url_signature",
    ),
    // A password with no user name (`redis://:pass@host`): the rule at the end
    // of this tier needs a user. The password takes no `/`, so
    // `http://:3000/@vite/…` survives, and a leading `$`, `<`, `{` or `[` is a
    // variable, a placeholder or a marker.
    (
        r#"[a-zA-Z][a-zA-Z0-9+\-.]*://:[^@\s/"'\\<>`${\[][^@\s/"'\\<>`]*@[^\s"'\\<>`]+"#,
        "url_credentials",
    ),
    // `curl -u user:password`, up to the end of that command: `|`, `;`, `&&`
    // and a lone `&` before whitespace (the background operator) start another
    // one, whose `-u` (`sudo -u`, `docker run -u`) is not a login,
    // and so does a line end, also the `\n` escape of a JSON-encoded command.
    // A password that starts with `$`, `<`, `{` or `[` is a variable, a placeholder
    // or an earlier marker, as in the next rule.
    (
        concat!(
            r"\bcurl(?:\.exe)?\b(?:&[^\s|;&\\]|[^\r\n|;&\\]|\\[^nr\r\n]|\\\r?\n)*?\s(?:-[A-Za-z]*u[ \t]*|--user(?:=|[ \t]+))(?P<secret>",
            r#""[^":\\<\[\r\n]*:(?:[^"\\\r\n$<{\[]|\\[^\r\n])(?:[^"\\\r\n]|\\.)*""#,
            r"|'[^':<\[\r\n]*:[^'\r\n$<{\[][^'\r\n]*'",
            r#"|[^\s"'\\:<\[|;&]*:(?:"(?:[^"\\\r\n$<{\[]|\\[^\r\n])(?:[^"\\\r\n]|\\.)*"|'[^'\r\n$<{\[][^'\r\n]*'|(?:[^\s"'\\|;&<>()`${\[/]|\\[^\sA-Za-z0-9"'\\])(?:[^\s"'\\|;&<>()`]|\\[^\sA-Za-z0-9"'\\])*))"#,
        ),
        "cli_password",
    ),
    // `--password VALUE` and `--db-password VALUE`. An unquoted value needs a
    // digit or a symbol, which separates it from prose that names the flag
    // ("pass --password instead"); an all-letter one is therefore missed.
    (
        concat!(
            r#"(?:^|[\s"'`(\[])--(?:[a-z0-9]+-)*password(?:=|[ \t]+)(?P<secret>"#,
            r#""(?:[^"\\\r\n$<{\[]|\\[^\r\n])(?:[^"\\\r\n]|\\.)*"|'[^'\r\n$<{\[][^'\r\n]*'"#,
            r#"|(?:[0-9!@^]|[A-Za-z_][A-Za-z_.,:/?-]*(?:[0-9!@#%^*+=~]|\\[^\sA-Za-z0-9"'\\])|\\[^\sA-Za-z0-9"'\\])(?:[^\s"'\\|;&<>()`]|\\[^\sA-Za-z0-9"'\\])*)"#,
        ),
        "cli_password",
    ),
    // URL-embedded credentials: scheme://user:pass@host.
    (
        r"[a-zA-Z][a-zA-Z0-9+\-.]*://[^:/\s]+:[^@\s]+@[^\s]+",
        "url_credentials",
    ),
    // Auth-bearing HTTP headers carrying an opaque value: AWS SigV4's
    // `X-Amz-Security-Token`, `X-Api-Key`, GitLab's `Private-Token`, Azure's
    // `Ocp-Apim-Subscription-Key`. Neither of the rules above reaches these:
    // the `bearer\s+` rule needs the literal scheme keyword, and the generic
    // env-var rule below needs an `UPPER_SNAKE_TOKEN=` shape that a
    // kebab-case header name never matches. Tool output echoing a curl
    // invocation is the usual way they reach capture.
    //
    // A `key` or `token` suffix alone does not imply a secret.
    // `Idempotency-Key`, `Continuation-Token` and storage partition keys use
    // it for values that carry no credential and stay useful when reading
    // captured output, so that suffix must be qualified by an auth word.
    // Unambiguous words (`password`, `authorization`) stand alone.
    //
    // `secret` is a third suffix and takes an auth word too. Alone, it names a
    // secret rather than holding one: a Kubernetes secret volume writes
    // `secret:` with `secretName:` on the next line, which `\s*` would read
    // as the value, and Helm charts take `existingSecret: <name>`. Qualified,
    // it is how OAuth clients spell their secret outside snake_case, the only
    // spelling the env rules below catch: `clientSecret` in the
    // `AZURE_CREDENTIALS` JSON `azure/login` reads, `ClientSecret` in
    // Microsoft.Identity.Web's `appsettings.json`, and `client-secret` in a
    // Spring Boot client registration.
    // <https://kubernetes.io/docs/concepts/configuration/secret/>
    // <https://learn.microsoft.com/en-us/azure/developer/github/connect-from-azure-secret>
    // <https://learn.microsoft.com/en-us/entra/msidweb/authentication/client-secrets>
    // <https://docs.spring.io/spring-boot/reference/security/oauth2.html>
    //
    // The hyphen between the auth word and the suffix is optional: JSON keys
    // and connection strings write the two as one word. `sts assume-role` and
    // the `credential_process` JSON of `configure export-credentials` print
    // `SecretAccessKey` and `SessionToken` (`iam create-access-key` prints the
    // first), and `sso get-role-credentials` spells them in camelCase. Azure
    // Service Bus and Event Hubs connection strings carry `SharedAccessKey=`,
    // and SignalR's carry `AccessKey=`. `nextToken` and `PartitionKey` still
    // lack an auth word, and in `SharedAccessKeyName=` the name runs on past
    // the suffix, so all three stay as written.
    // <https://docs.aws.amazon.com/cli/latest/reference/sts/assume-role.html>
    // <https://docs.aws.amazon.com/sdkref/latest/guide/feature-process-credentials.html>
    // <https://docs.aws.amazon.com/cli/latest/reference/sso/get-role-credentials.html>
    // <https://learn.microsoft.com/en-us/azure/event-hubs/event-hubs-get-connection-string>
    // <https://learn.microsoft.com/en-us/azure/azure-signalr/concept-connection-string>
    //
    // The value floor keeps short literals such as CORS
    // `Access-Control-Allow-Credentials: true` intact. A single clean Tier-2
    // marker (`[REDACTED:<kind>]` with no unredacted prefix or suffix) is left
    // alone so the header keeps its name and specific label, whereas a marker
    // accompanied by any unredacted token character (`…[REDACTED:<kind>].tail`)
    // is redacted whole so composite suffixes cannot leak in clear.
    //
    // The view decodes one level of JSON escaping. JSON printed inside a JSON
    // string (`\\\"`) still reaches the rule with backslashes before its
    // quotes, so the quote around a key or value accepts them; a `.env`
    // nested that deep is not covered (#1963).
    //
    // A single quote works like an unescaped double one around a key or a
    // value, as it does in the bare `token` rule and the env rules below, and
    // the value still ends at the closing quote. Python prints a dict's
    // strings in single quotes, and `console.log` formats an object with
    // `util.inspect`, which does the same, so a script that prints its
    // settings writes `{'password': '…'}` or `{ password: '…' }`.
    // <https://docs.python.org/3/tutorial/datastructures.html#dictionaries>
    // <https://nodejs.org/api/util.html#utilinspectobject-options>
    //
    // The separator also takes `=>`, as the env rules below do: Ruby and
    // Elixir print a hash or map as `{"password" => "…"}` (`:password =>` for
    // a Ruby symbol key), and PHP and Perl arrays use the same arrow. Without
    // it the `=` matched, the `>` failed the value class, and the secret was
    // stored in clear.
    //
    // A quoted value (plain `"…"` / `\"…\"` or `'…'`) reaches its closing
    // quote, accepting non-whitespace symbols such as `@`, `#`, `$`, `!` and
    // `;` while keeping the closing quote outside `secret` so JSON and dicts
    // stay valid. Brackets and braces stay out so a lone `[REDACTED:…]`
    // marker, a `[placeholder]` literal or a `${VAR}` / `{{VAR}}` template
    // keeps its form; unquoted values stay on token68 so `(optional)` or
    // `<token>` prose survives, and serve as the fallback for truncated
    // quotes.
    // Passwords the rule below misses: under its 8-character floor, or with a
    // space. It runs first, so a phrase is not left half redacted by the
    // unquoted branch there. Only the value goes. A phrase never runs past an
    // escaped quote: inside an encoded JSON string that is where the value
    // ends, and the fields after it are not the password.
    (
        r#"(?i)(?:password|passwd|passphrase|pwd)(?:\\*"|')?[ \t]*(?:=>|[=:])[ \t]*\\*"(?P<secret>(?P<value>[^\s"\\\[\]{}$<%][^\s"\\]{0,6}|[^\s"\\\[\]{}$<%](?:[^"\\\r\n]|\\[^"\r\n])*?[ \t](?:[^"\\\r\n]|\\[^"\r\n])*?))\\*"(?:[ \t\r\n,;:)}\]&|\\.]|$)"#,
        "password",
    ),
    (
        r#"(?i)(?:password|passwd|passphrase|pwd)(?:\\*"|')?[ \t]*(?:=>|[=:])[ \t]*'(?P<secret>(?P<value>[^\s'\\\[\]{}$<%][^\s'\\]{0,6}|[^\s'\\\[\]{}$<%][^'\\\r\n]*?[ \t][^'\\\r\n]*?))'(?:[ \t\r\n,;:)}\]&|\\.]|$)"#,
        "password",
    ),
    // The password of a connection string, `…;Pwd=…;`, up to the next `;`.
    (
        r#"(?i);[ \t]*(?:pwd|password)=(?P<secret>(?P<value>[^\s;"'\\][^;"'\\\r\n]*))"#,
        "password",
    ),
    // <https://www.gnu.org/software/inetutils/manual/html_node/The-_002enetrc-file.html>
    // A whole `.netrc` entry, on one line or several.
    (
        concat!(
            netrc_host!(),
            netrc_login!(),
            netrc_gap!(),
            "password",
            netrc_gap!(),
            "(?P<secret>(?P<value>",
            netrc_password!(),
            "))"
        ),
        "password",
    ),
    // The new password of an edited `.netrc` entry, after the removed line.
    (
        concat!(
            netrc_host!(),
            netrc_login!(),
            netrc_gap!(),
            "password",
            r"[ \t]+[^\r\n]+\r?\n\+[ \t]*password[ \t]+",
            "(?P<secret>(?P<value>",
            netrc_password!(),
            "))"
        ),
        "password",
    ),
    // A `.netrc` entry with a bare host name, no `login`, or `default`. Prose reads
    // the same, so the password needs more than letters.
    (
        concat!(
            "(?:",
            netrc_host!(),
            "(?:",
            netrc_gap!(),
            "account",
            netrc_gap!(),
            netrc_word!(),
            ")?",
            r"|\b(?:machine",
            netrc_gap!(),
            netrc_word!(),
            "|default)",
            netrc_login!(),
            ")",
            netrc_gap!(),
            "password",
            netrc_gap!(),
            r#"(?P<secret>(?P<value>[A-Za-z.,;:!?()'`*-]*[^\sA-Za-z.,;:!?()'`*"\\-]"#,
            netrc_password!(),
            "?))"
        ),
        "password",
    ),
    // npm's `_auth=` and the `"auth"` of a Docker `config.json`: the base64 of
    // `user:password`. The value has to hold an encoded `:` after an ASCII user
    // name, one alternative for each place it can take in a group of four
    // characters, so `"auth":"required"` and `_auth = userOptions` stay.
    // <https://docs.npmjs.com/cli/v11/configuring-npm/npmrc#auth-related-configuration>
    // <https://docs.docker.com/reference/cli/docker/login/>
    (
        concat!(
            r#"(?:(?:^|[^A-Za-z0-9])(?i:_auth)(?:[ \t]*[=:][ \t]*|[ \t]+)(?:\\*"|')?|(?:\\*"|')_?auth(?:\\*"|')\s*(?:=>|:)\s*(?:\\*"|'))"#,
            "(?P<secret>(?:",
            base64_ascii!(),
            "[A-Za-z0-9+/])*",
            "(?:[I-Za-f][DTjz][o-r][A-Za-z0-9+/=]|[I-Za-f][A-HQ-Xg-nw-z0-3][AEIMQUYcgkosw048]6|",
            base64_ascii!(),
            r"[A-Za-z0-9+/]O[g-v][A-Za-z0-9+/][A-Za-z0-9+/=])",
            r"(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}(?:==)?|[A-Za-z0-9+/]{3}=?)?)",
            r"(?:[^A-Za-z0-9+/=]|$)",
        ),
        "auth_header",
    ),
    (
        r#"(?i)\b(?P<secret>[A-Za-z0-9_-]*(?:authentication|authorization|credentials?|password|passwd|apikey|accountkey|authtoken|[a-z0-9]*(?:api|auth|access|secret|security|private|session|refresh|client|consumer|subscription|app|bearer)-?(?:key|token|secret))(?:\\*"|')?\s*(?:=>|[=:])\s*\\*"(?:(?:basic|bearer|digest|token|apikey)\s+)?(?:[^\s"\\\[\]{}]+(?-i:\[REDACTED:[a-z_]+\])(?:[^\s"\\\[\]{}]|(?-i:\[REDACTED:[a-z_]+\]))*|(?-i:\[REDACTED:[a-z_]+\])+[^\s"\\\[\]{}](?:[^\s"\\\[\]{}]|(?-i:\[REDACTED:[a-z_]+\]))*|[^\s"\\\[\]{}]{8,}))\\*""#,
        "auth_header",
    ),
    (
        r#"(?i)\b(?P<secret>[A-Za-z0-9_-]*(?:authentication|authorization|credentials?|password|passwd|apikey|accountkey|authtoken|[a-z0-9]*(?:api|auth|access|secret|security|private|session|refresh|client|consumer|subscription|app|bearer)-?(?:key|token|secret))(?:\\*"|')?\s*(?:=>|[=:])\s*'(?:(?:basic|bearer|digest|token|apikey)\s+)?(?:[^\s'\\\[\]{}]+(?-i:\[REDACTED:[a-z_]+\])(?:[^\s'\\\[\]{}]|(?-i:\[REDACTED:[a-z_]+\]))*|(?-i:\[REDACTED:[a-z_]+\])+[^\s'\\\[\]{}](?:[^\s'\\\[\]{}]|(?-i:\[REDACTED:[a-z_]+\]))*|[^\s'\\\[\]{}]{8,}))'"#,
        "auth_header",
    ),
    (
        r#"(?i)\b[A-Za-z0-9_-]*(?:authentication|authorization|credentials?|password|passwd|apikey|accountkey|authtoken|[a-z0-9]*(?:api|auth|access|secret|security|private|session|refresh|client|consumer|subscription|app|bearer)-?(?:key|token|secret))(?:\\*"|')?\s*(?:=>|[=:])\s*(?:\\*"|')?(?:(?:basic|bearer|digest|token|apikey)\s+)?"?(?:[A-Za-z0-9._~+/=-]+(?-i:\[REDACTED:[a-z_]+\])(?:[A-Za-z0-9._~+/=-]|(?-i:\[REDACTED:[a-z_]+\]))*|(?-i:\[REDACTED:[a-z_]+\])+[A-Za-z0-9._~+/=-](?:[A-Za-z0-9._~+/=-]|(?-i:\[REDACTED:[a-z_]+\]))*|[A-Za-z0-9._~+/=-]{8,})"#,
        "auth_header",
    ),
    // A bare `token` key: the rule above needs an auth word before `token`,
    // but a hook spool entry stores ai-memory's root bearer (64 hex
    // characters from `generate-auth-token`) as `"token":"…"` (#1982), and
    // Vault and many CLI config files use the same key. The key also names
    // tokenizer output and short literals, so the value floor is 32: longer
    // than a word, shorter than a generated credential. Like `auth_header`, a
    // quoted value takes symbols up to its closing quote while keeping that
    // quote outside `secret`, a Tier-2 marker accompanied by unredacted token
    // bytes is redacted whole, and a lone clean marker keeps its specific
    // label. A `-` before the key makes it a header name such as
    // `Continuation-Token`, which stays the rule above's call; the character
    // before the key is context, not part of the redaction.
    (
        r#"(?i)(?:^|[^A-Za-z0-9_-])(?P<secret>token(?:\\*"|')?\s*(?:=>|[=:])\s*\\*"(?:[^\s"\\\[\]{}]+(?-i:\[REDACTED:[a-z_]+\])(?:[^\s"\\\[\]{}]|(?-i:\[REDACTED:[a-z_]+\]))*|(?-i:\[REDACTED:[a-z_]+\])+[^\s"\\\[\]{}](?:[^\s"\\\[\]{}]|(?-i:\[REDACTED:[a-z_]+\]))*|[^\s"\\\[\]{}]{32,}))\\*""#,
        "auth_header",
    ),
    (
        r#"(?i)(?:^|[^A-Za-z0-9_-])(?P<secret>token(?:\\*"|')?\s*(?:=>|[=:])\s*'(?:[^\s'\\\[\]{}]+(?-i:\[REDACTED:[a-z_]+\])(?:[^\s'\\\[\]{}]|(?-i:\[REDACTED:[a-z_]+\]))*|(?-i:\[REDACTED:[a-z_]+\])+[^\s'\\\[\]{}](?:[^\s'\\\[\]{}]|(?-i:\[REDACTED:[a-z_]+\]))*|[^\s'\\\[\]{}]{32,}))'"#,
        "auth_header",
    ),
    (
        r#"(?i)(?:^|[^A-Za-z0-9_-])(?P<secret>token(?:\\*"|')?\s*(?:=>|[=:])\s*(?:\\*"|')?(?:[A-Za-z0-9._~+/=-]+(?-i:\[REDACTED:[a-z_]+\])(?:[A-Za-z0-9._~+/=-]|(?-i:\[REDACTED:[a-z_]+\]))*|(?-i:\[REDACTED:[a-z_]+\])+[A-Za-z0-9._~+/=-](?:[A-Za-z0-9._~+/=-]|(?-i:\[REDACTED:[a-z_]+\]))*|[A-Za-z0-9._~+/=-]{32,}))"#,
        "auth_header",
    ),
    // Provider-specific env-var assignments (kept explicit for clarity
    // and so that bare `OPENAI_API_KEY=anything-at-all` still triggers
    // even without `sk-` shape). This rule and the three below share
    // [`env_secret_value`].
    (
        concat!(
            r#"(?i)(ANTHROPIC_API_KEY|OPENAI_API_KEY|OPENROUTER_API_KEY|VOYAGE_API_KEY|MISTRAL_API_KEY|GROQ_API_KEY|HF_TOKEN|HUGGINGFACE_TOKEN|AWS_(SECRET_)?ACCESS_KEY[A-Z_]*|GITHUB_TOKEN|GH_TOKEN|GITLAB_TOKEN|GOOGLE_API_KEY|GEMINI_API_KEY|OLLAMA_API_KEY|AWS_BEARER_TOKEN_BEDROCK)(?:\\*"|')?\s*(?:=>|[=:])\s*"#,
            env_secret_value!()
        ),
        "env_secret",
    ),
    // Generic env-var catch-all: any *_KEY / *_TOKEN / *_SECRET /
    // *_PASSWORD / *_CREDENTIAL[S] / *_PRIVATE_KEY assignment.
    (
        concat!(
            r#"(?i)\b[A-Z][A-Z0-9_]*_(KEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|CREDENTIALS|PRIVATE_KEY)(?:\\*"|')?\s*(?:=>|[=:])\s*"#,
            env_secret_value!()
        ),
        "env_secret",
    ),
    // The suffixes one step outside those: `*_KEY_ID` (the other half of an
    // S3 pair, e.g. `LITESTREAM_ACCESS_KEY_ID`), `*_PASSPHRASE`,
    // `*_SIGNING_KEY`, and `*_PEPPER` / `*_SALT`, which turn a stolen hash
    // table into a usable one. Uppercase only, the environment-variable
    // convention: as code identifiers (`api_key_id`, `password_salt`) they are
    // ordinary column and field names, and redaction is irreversible.
    (
        concat!(
            r#"\b[A-Z][A-Z0-9_]*_(KEY_ID|PASSPHRASE|SIGNING_KEY|PEPPER|SALT)(?:\\*"|')?\s*(?:=>|[=:])\s*"#,
            env_secret_value!()
        ),
        "env_secret",
    ),
    // A bare `SECRET`, which the generic rule's `*_` prefix misses, and
    // `*_PASS`/`*_PWD`, whose required prefix keeps the shell's `PWD` and a
    // test runner's `PASS:`. Uppercase only, and `:` only after a quoted key:
    // `SECRET: …` also labels prose, and `RENDER_PASS: u32` a constant's type.
    // The value floor is the client scrub's, which keeps `NETKIT_PASS = 0,`;
    // a value that starts with `$`, `<`, `{` or `[` is a variable or a
    // placeholder, and a value other than an earlier marker is checked by
    // [`is_placeholder_value`], which also keeps an unquoted function call
    // (`SHADOW_PASS = createPass(gl)`) for this rule's keys.
    // A closing quote stays, as it does after the rules above.
    (
        concat!(
            r#"\b(?:SECRET|[A-Z][A-Z0-9_]*_(?:PASS|PWD))(?:(?:\\*"|')?[ \t]*(?:=>|=)|(?:\\*"|')[ \t]*:)[ \t]*(?:(?P<value>"#,
            r#"\\*"[^"\\\r\n$<{\[](?:[^"\\\r\n]|\\[^\r\n]){5,}"#,
            r"|'[^'\r\n$<{\[][^'\r\n]{5,}",
            r#"|[^\s"'\\$<{\[=>,;][^\s"'\\]{5,})|(?:\[REDACTED:[a-z_]+\])+[^\s"'\\,;}\])\[]+(?:[^\s"'\\,;}\])\[]|(?:\[REDACTED:[a-z_]+\]))*)"#,
        ),
        "env_secret",
    ),
    // An unquoted `passphrase` or `pwd`. The value needs a digit or a symbol,
    // which separates it from prose, code references and type names.
    (
        r#"(?i)(?:passphrase|pwd)(?:\\*"|')?[ \t]*(?:=>|[=:])[ \t]*(?P<secret>(?P<value>(?:[0-9!@^]|[A-Za-z_][A-Za-z_.,:/?-]*[0-9!@#%^*+=~])[^\s"'\\|;&<>()`]*))"#,
        "password",
    ),
    // Rails' and Phoenix's `secret_key_base`, which the keys of their signed
    // and encrypted cookies derive from. `_BASE` is outside every suffix
    // above, and besides the `SECRET_KEY_BASE` environment variable the name
    // is written in lowercase or in Ruby/Elixir `=>` maps: decrypted Rails
    // credentials read `secret_key_base: …`, a Phoenix endpoint config sets
    // `secret_key_base: "…"`, and `ENV.to_h.inspect` / Elixir maps write
    // `"SECRET_KEY_BASE" => "…"` or `%{"secret_key_base" => "…"}`.
    // <https://guides.rubyonrails.org/security.html#session-storage>
    // <https://hexdocs.pm/phoenix/deployment.html#handling-of-your-application-secrets>
    (
        concat!(
            r#"(?i)\bsecret_key_base(?:\\*"|')?\s*(?:=>|[=:])\s*"#,
            env_secret_value!()
        ),
        "env_secret",
    ),
    // Filesystem paths that commonly contain credentials. The separator
    // class is `[\\/]` and an optional `X:` drive prefix is accepted so a
    // Windows agent echoing `C:\Users\alice\.ssh\id_rsa` is redacted the
    // same way as `/home/user/.ssh/id_rsa`. Case-insensitive because NTFS
    // is; Unix paths stay covered because they still start with `/`.
    (
        r"(?i)(?:[A-Za-z]:)?(?:[\\/][^\\/\s]+)*[\\/]\.ssh(?:[\\/][^\s]+)?",
        "credential_path",
    ),
    (
        r"(?i)(?:[A-Za-z]:)?(?:[\\/][^\\/\s]+)*[\\/]\.aws(?:[\\/][^\s]+)?",
        "credential_path",
    ),
    (
        r"(?i)(?:[A-Za-z]:)?(?:[\\/][^\\/\s]+)*[\\/]\.kube(?:[\\/][^\s]+)?",
        "credential_path",
    ),
    (
        r"(?i)(?:[A-Za-z]:)?(?:[\\/][^\\/\s]+)*[\\/]\.config[\\/]gcloud(?:[\\/][^\s]+)?",
        "credential_path",
    ),
    (
        r"(?i)(?:[A-Za-z]:)?(?:[\\/][^\\/\s]+)*[\\/]\.gnupg(?:[\\/][^\s]+)?",
        "credential_path",
    ),
];

/// Stateful sanitizer. Cheap to clone — wraps an `Arc` of compiled
/// patterns. Construct once at startup, then pass everywhere by clone.
#[derive(Clone)]
pub struct Sanitizer {
    inner: Arc<SanitizerInner>,
}

struct SanitizerInner {
    patterns: Vec<Pattern>,
    allowlist: Vec<String>,
    escapes: Regex,
    /// Token-boundary variant of the `ai_memory_key` rule, built on the first
    /// page-path check ([`Sanitizer::path_carries_credential`]) so a sanitizer
    /// that never checks a path never compiles it.
    ai_memory_key_path_pattern: Arc<OnceLock<Option<Regex>>>,
    /// Start-anchored (`\A(?:…)`) variants of left-anchored patterns, built
    /// lazily on the first input that actually drops a gluing control char so
    /// clean inputs never compile them.
    anchored_patterns: Arc<OnceLock<Vec<Option<Regex>>>>,
    /// Case-insensitive variants of the uppercase-prefix key rules
    /// ([`FOLDED_PREFIX_KEYS`]), built on the first page-path check.
    folded_prefix_patterns: Arc<OnceLock<Vec<(&'static str, Regex)>>>,
}

/// Built-in key rules with a fixed uppercase prefix, by label and the prefix
/// as it appears in the rule. A slugifier that lowercases a page title turns
/// such a key into one these rules no longer match (`akia…`), so page paths
/// are also checked against them case-insensitively, after a token boundary.
/// Left out because, folded, they match ordinary lowercase words or hex: the
/// short unanchored `AIza` and `EAA` (`enraizados…`, `…feaa0c…`) and the
/// mostly lowercase `pypi-AgE` (`pypi-agent-…`).
const FOLDED_PREFIX_KEYS: &[(&str, &str)] = &[
    ("aws_key", "(?:AKIA|ASIA)"),
    ("google_api_key", r"AQ\.Ab"),
    ("google_oauth", "GOCSPX-"),
    ("atlassian_token", "ATATT3"),
    ("age_key", "AGE-SECRET-KEY-1"),
    ("sendgrid_key", r"SG\."),
];

#[derive(Clone)]
struct Pattern {
    re: Regex,
    label: &'static str,
    /// A built-in rule whose match must include context that is not itself
    /// secret (a line end) redacts only its `secret` capture group. A `value`
    /// group is checked by [`is_placeholder_value`].
    captures: bool,
    boundary_mode: BoundaryMode,
    /// How this rule trims unquoted values or token tails that run straight
    /// into a following recognised key (#3353).
    trim: EmbeddedKeyTrim,
    /// Set exactly when `boundary_mode` is [`BoundaryMode::SplitLead`].
    split: Option<Arc<SplitPattern>>,
}

/// The one label the allowlist never exempts: no project codename belongs
/// inside a private key, and a short entry would otherwise match key bodies.
const PRIVATE_KEY_LABEL: &str = "private_key";

impl std::fmt::Debug for Sanitizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sanitizer")
            .field("patterns", &self.inner.patterns.len())
            .field("allowlist", &self.inner.allowlist.len())
            .finish()
    }
}

/// Maximum distinct `allow_text` entries accepted in one `write-page` request.
pub const MAX_ALLOW_TEXT_ENTRIES: usize = 16;

/// Minimum UTF-8 byte length of a trimmed, non-ignorable `allow_text` entry.
pub const MIN_ALLOW_TEXT_BYTES: usize = 4;

/// Minimum Unicode scalar count of a trimmed, non-ignorable `allow_text` entry.
pub const MIN_ALLOW_TEXT_CHARS: usize = 4;

/// Maximum UTF-8 byte length of a non-ignorable `allow_text` entry.
pub const MAX_ALLOW_TEXT_BYTES: usize = 256;

/// Validation error for per-write `allow_text` entries (`write-page --allow-text`, #2704).
///
/// Carries no raw entry text so formatting or logging an error never leaks a
/// caller-supplied secret fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowTextError {
    /// An entry is empty or contains only whitespace and default-ignorable characters.
    Blank,
    /// An entry contains a control or bidi-override character (`\r`, `\n`, `\0`, `\t`, etc.).
    ControlChar,
    /// An entry's non-ignorable trimmed length falls outside `4..=256` bytes (`>= 4` chars).
    LengthOutOfBounds,
    /// An entry contains no ASCII alphanumeric character (`A-Za-z0-9`).
    MissingAsciiAlphanumeric,
    /// More than [`MAX_ALLOW_TEXT_ENTRIES`] distinct entries were supplied.
    TooManyEntries,
}

impl AllowTextError {
    /// Human-readable error message safe for HTTP 422 responses.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Blank => "allow_text entries must not be blank",
            Self::ControlChar => "allow_text entries must not contain control characters",
            Self::LengthOutOfBounds => {
                "allow_text entries must be 4..=256 bytes (at least 4 characters) after trimming"
            }
            Self::MissingAsciiAlphanumeric => {
                "allow_text entries must contain at least one ASCII alphanumeric character"
            }
            Self::TooManyEntries => "allow_text accepts at most 16 entries per write",
        }
    }
}

impl std::fmt::Display for AllowTextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for AllowTextError {}

fn strip_default_ignorable(input: &str) -> String {
    if input.contains(is_default_ignorable) {
        input
            .chars()
            .filter(|c| !is_default_ignorable(*c))
            .collect()
    } else {
        input.to_owned()
    }
}

/// Validate, normalize (strip Unicode `Default_Ignorable_Code_Point` characters),
/// and deduplicate per-write `allow_text` entries (#2704).
///
/// # Errors
/// Returns [`AllowTextError`] when any entry contains a control character, is
/// blank after stripping ignorable characters, has trimmed length outside
/// `4..=256` bytes (`< 4` characters) or untrimmed non-ignorable length above
/// `256` bytes, lacks an ASCII alphanumeric byte, or when more than
/// [`MAX_ALLOW_TEXT_ENTRIES`] unique entries are supplied.
pub fn validate_allow_text(entries: &[String]) -> Result<Vec<String>, AllowTextError> {
    let mut deduped: Vec<String> = Vec::with_capacity(entries.len().min(MAX_ALLOW_TEXT_ENTRIES));
    for entry in entries {
        if entry
            .chars()
            .any(|c| c.is_control() || is_stripped_control(c))
        {
            return Err(AllowTextError::ControlChar);
        }
        let stripped = strip_default_ignorable(entry);
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            return Err(AllowTextError::Blank);
        }
        if trimmed.len() < MIN_ALLOW_TEXT_BYTES
            || trimmed.chars().count() < MIN_ALLOW_TEXT_CHARS
            || trimmed.len() > MAX_ALLOW_TEXT_BYTES
            || stripped.len() > MAX_ALLOW_TEXT_BYTES
        {
            return Err(AllowTextError::LengthOutOfBounds);
        }
        if !trimmed.bytes().any(|b| b.is_ascii_alphanumeric()) {
            return Err(AllowTextError::MissingAsciiAlphanumeric);
        }
        if !deduped.contains(&stripped) {
            if deduped.len() == MAX_ALLOW_TEXT_ENTRIES {
                return Err(AllowTextError::TooManyEntries);
            }
            deduped.push(stripped);
        }
    }
    Ok(deduped)
}

/// What a one-write exemption changes, from [`Sanitizer::exemption_report`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExemptionReport {
    /// Entries that keep no redaction on their own, in the order given.
    pub unmatched: Vec<String>,
    /// Redaction kinds the entries keep, with how many of each, in pattern
    /// order.
    pub kept: Vec<(&'static str, usize)>,
}

/// User-tunable sanitizer settings. Mirrors the `[sanitize]` section
/// of `config.toml`.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SanitizeConfig {
    /// Additional regex patterns to redact. Compiled once at startup;
    /// invalid regex aborts startup with a clear error.
    pub extra_patterns: Vec<String>,
    /// Substrings that should *never* be redacted, even if a pattern
    /// matches them. Useful when a project codename collides with the
    /// generic env-var catch-all (e.g. "PROJECT_TOKEN" the user wants
    /// to keep visible).
    pub allowlist: Vec<String>,
}

impl Sanitizer {
    /// Build a sanitizer from built-in patterns plus the operator's
    /// extras. Returns an error if any extra pattern fails to compile.
    ///
    /// # Errors
    /// Returns [`regex::Error`] when an entry in `extra_patterns` is
    /// not a valid regex.
    pub fn new(cfg: &SanitizeConfig) -> Result<Self, regex::Error> {
        let mut patterns = Vec::with_capacity(BUILTIN_PATTERNS.len() + cfg.extra_patterns.len());
        for (p, label) in BUILTIN_PATTERNS {
            let re = Regex::new(p)?;
            let captures = re
                .capture_names()
                .any(|name| matches!(name, Some("secret" | "value")));
            let boundary_mode = classify_boundary_mode(p, label, false);
            let trim = classify_embedded_key_trim(p, label, false);
            patterns.push(Pattern {
                re,
                label,
                captures,
                boundary_mode,
                trim,
                split: None,
            });
        }
        for p in &cfg.extra_patterns {
            let re = Regex::new(p)?;
            let split = split_custom_pattern(p).map(Arc::new);
            let boundary_mode = if split.is_some() {
                BoundaryMode::SplitLead
            } else {
                classify_boundary_mode(p, "custom", true)
            };
            patterns.push(Pattern {
                re,
                label: "custom",
                captures: false,
                boundary_mode,
                trim: EmbeddedKeyTrim::None,
                split,
            });
        }
        Ok(Self {
            inner: Arc::new(SanitizerInner {
                patterns,
                // A blank entry is a substring of every match and would turn
                // redaction off entirely. `Config::load` warns about it.
                // Default-ignorable characters are stripped so `allowlist`
                // entries match the stripped view in `allowlisted`.
                allowlist: cfg
                    .allowlist
                    .iter()
                    .map(|entry| strip_default_ignorable(entry))
                    .filter(|entry| !entry.trim().is_empty())
                    .collect(),
                escapes: Regex::new(ESCAPE_SEQUENCES)?,
                ai_memory_key_path_pattern: Arc::default(),
                anchored_patterns: Arc::default(),
                folded_prefix_patterns: Arc::default(),
            }),
        })
    }

    /// Built-in-only sanitizer (no operator extras, no allowlist).
    /// Convenient for tests and zero-config callers.
    #[must_use]
    pub fn builtin() -> Self {
        Self::new(&SanitizeConfig::default()).expect("built-in patterns compile")
    }

    /// Whether this sanitizer includes any operator-configured
    /// `[sanitize].extra_patterns` beyond the built-in pattern set.
    ///
    /// Callers that apply a bounded pre-scrub window for built-in rules must
    /// scrub the full text when this returns `true`, because custom regexes
    /// can depend on context past the window (such as a multi-line delimited
    /// block or an end-of-text `$` anchor).
    #[must_use]
    pub fn has_extra_patterns(&self) -> bool {
        self.inner.patterns.len() > BUILTIN_PATTERNS.len()
    }

    /// A copy of this sanitizer that also exempts `entries`, for one reviewed
    /// operator write (`write-page --allow-text`, #2704). An entry works like
    /// a `[sanitize].allowlist` entry: a match that contains it is kept. Blank
    /// or ignorable-only entries are dropped and a private key is still never
    /// exempted. `self` is unchanged, so the exemption ends with the write that
    /// uses the copy.
    #[must_use]
    pub fn with_extra_allowlist(&self, entries: &[String]) -> Self {
        let mut allowlist = self.inner.allowlist.clone();
        for entry in entries {
            let clean = strip_default_ignorable(entry);
            if !clean.trim().is_empty() && !allowlist.contains(&clean) {
                allowlist.push(clean);
            }
        }
        Self {
            inner: Arc::new(SanitizerInner {
                patterns: self.inner.patterns.clone(),
                allowlist,
                escapes: self.inner.escapes.clone(),
                ai_memory_key_path_pattern: Arc::clone(&self.inner.ai_memory_key_path_pattern),
                anchored_patterns: Arc::clone(&self.inner.anchored_patterns),
                folded_prefix_patterns: Arc::clone(&self.inner.folded_prefix_patterns),
            }),
        }
    }

    /// What exempting `entries` changes when `texts` are scrubbed: the entries
    /// that do not strictly reduce the total number of redactions on their own,
    /// and how many net redactions of each kind the matched entries keep
    /// together. Checking total redaction count prevents a Tier-2→Tier-3 or
    /// overlapping-pattern cascade (where skipping an inner or outer rule leaves
    /// another rule redacting the same secret) from counting as an exemption.
    #[must_use]
    pub fn exemption_report(&self, entries: &[String], texts: &[&str]) -> ExemptionReport {
        let mut labels: Vec<&'static str> = Vec::new();
        for pattern in &self.inner.patterns {
            if !labels.contains(&pattern.label) {
                labels.push(pattern.label);
            }
        }
        let count_label = |outputs: &[String], label: &str| -> usize {
            let marker = format!("[REDACTED:{label}]");
            outputs.iter().map(|out| out.matches(&marker).count()).sum()
        };
        let total_redactions = |outputs: &[String]| -> usize {
            labels.iter().map(|label| count_label(outputs, label)).sum()
        };

        let base: Vec<String> = texts.iter().map(|text| self.scrub(text)).collect();
        let base_total = total_redactions(&base);
        let mut unmatched = Vec::new();
        let mut matched_entries = Vec::new();
        for entry in entries {
            let alone = self.with_extra_allowlist(std::slice::from_ref(entry));
            let alone_outputs: Vec<String> = texts.iter().map(|text| alone.scrub(text)).collect();
            if total_redactions(&alone_outputs) < base_total {
                matched_entries.push(entry.clone());
            } else {
                unmatched.push(entry.clone());
            }
        }
        if matched_entries.is_empty() {
            return ExemptionReport {
                unmatched,
                kept: Vec::new(),
            };
        }

        let exempt = self.with_extra_allowlist(&matched_entries);
        let exempted: Vec<String> = texts.iter().map(|text| exempt.scrub(text)).collect();
        let per_label: Vec<(&'static str, usize, usize)> = labels
            .iter()
            .map(|&label| {
                (
                    label,
                    count_label(&base, label),
                    count_label(&exempted, label),
                )
            })
            .collect();
        // If an entry skipped one rule on a span only for a later rule to redact
        // it under a different label while genuinely exempting another span,
        // absorb the shifted count so `kept` never exceeds the net reduction.
        let mut shifted: usize = per_label
            .iter()
            .map(|&(_, before, after)| after.saturating_sub(before))
            .sum();
        let kept = per_label
            .into_iter()
            .filter_map(|(label, before, after)| {
                let raw_drop = before.saturating_sub(after);
                if raw_drop == 0 {
                    return None;
                }
                let absorbed = raw_drop.min(shifted);
                shifted -= absorbed;
                let net = raw_drop - absorbed;
                (net > 0).then_some((label, net))
            })
            .collect();
        ExemptionReport { unmatched, kept }
    }

    /// Scrub a single string. Each match is replaced with
    /// `[REDACTED:<kind>]` unless the matched substring contains an
    /// allowlist entry, in which case it is left alone.
    #[must_use]
    pub fn scrub(&self, input: &str) -> String {
        // Before the redaction passes: an escape inside a secret would
        // otherwise split it out of reach of every pattern below, while
        // `boundaries` preserves removed-character separation between a word
        // and a following or preceding anchored key.
        if !input.contains('\x1b') {
            let (out, boundaries) = self.strip_control_with_boundaries(input);
            return self.scrub_stripped(out, boundaries, None);
        }
        // An escape sequence's last byte can be the first character of a
        // credential glued after it (`\x1bPASSWORD=…`, `\x1b[AKIA…`), so two
        // more views are scrubbed: escapes losing only their control
        // characters, and escapes keeping their final byte. Every character
        // either redacts is redacted in the stored text as well (#3346).
        let mut stored_origin = Vec::new();
        let (stored, stored_bounds) =
            self.strip_controls(input, EscapeMode::Whole, Some(&mut stored_origin));
        let views: Vec<_> = [EscapeMode::ControlsOnly, EscapeMode::KeepFinal]
            .into_iter()
            .map(|mode| {
                let mut origin = Vec::new();
                let (text, bounds) = self.strip_controls(input, mode, Some(&mut origin));
                (mode, text, bounds, origin)
            })
            .filter(|(_, text, ..)| *text != stored)
            .collect();
        if views.is_empty() {
            return self.scrub_stripped(stored, stored_bounds, None);
        }
        let mut stored_track = RedactionTracker::new(stored.len());
        let out = self.scrub_stripped(stored, stored_bounds, Some(&mut stored_track));
        let mut in_stored = vec![false; input.len()];
        for &at in &stored_origin {
            in_stored[at] = true;
        }
        // For each input byte, the label a view redacted it with.
        let mut view_label: Vec<Option<&'static str>> = vec![None; input.len()];
        for (mode, text, bounds, origin) in views {
            let mut track = RedactionTracker::new(text.len());
            let _ = self.scrub_stripped(text.clone(), bounds, Some(&mut track));
            let mut start = 0;
            while start < text.len() {
                let Some(label) = track.label[start] else {
                    start += 1;
                    continue;
                };
                let run_id = track.run_id[start];
                let mut end = start;
                while end < text.len() && track.label[end].is_some() && track.run_id[end] == run_id
                {
                    end += 1;
                }
                let escaped: Vec<bool> = origin[start..end]
                    .iter()
                    .map(|&at| !in_stored[at])
                    .collect();
                if self.view_redaction_holds(mode, label, &text.as_bytes()[start..end], &escaped) {
                    for &at in &origin[start..end] {
                        view_label[at].get_or_insert(label);
                    }
                }
                start = end;
            }
        }
        let missed: Vec<Option<&'static str>> = stored_track
            .origin
            .iter()
            .map(|&at| view_label.get(*stored_origin.get(at)?).copied().flatten())
            .collect();
        redact_missed_bytes(&out, &missed)
    }

    /// Whether a redaction found only in an escape view (`run`, with
    /// `escaped` marking the bytes an escape sequence supplied) carries over
    /// to the stored text. Escape bytes inside a value could otherwise turn a
    /// placeholder or a value under the length floor
    /// (`password="\x1b[31mtrue\x1b[0m"`) into a secret, so they must all sit
    /// before the run's first `=` or `:`, in the key (`\x1bPASSWORD=…`). A
    /// credential/token rule's or an operator pattern's run with no such
    /// separator may hold them anywhere (`\x1b[AKIA…`, `AKIA\x1bIOSF…`), and
    /// in the escapes-as-text view, which is what the 3.8.4 client matched,
    /// it always carries over.
    fn view_redaction_holds(
        &self,
        mode: EscapeMode,
        label: &str,
        run: &[u8],
        escaped: &[bool],
    ) -> bool {
        let token = label == "custom"
            || self.inner.patterns[..CREDENTIAL_TIER_END]
                .iter()
                .any(|pattern| pattern.label == label);
        if token && mode == EscapeMode::ControlsOnly {
            return true;
        }
        let key_end = run
            .iter()
            .position(|b| matches!(b, b'=' | b':'))
            .unwrap_or(if token { run.len() } else { 0 });
        escaped[key_end..].iter().all(|escaped| !escaped)
    }

    /// The redaction passes over control-stripped `out`, optionally recording
    /// in `tracker` which of its bytes they redacted.
    fn scrub_stripped(
        &self,
        mut out: String,
        mut boundaries: Vec<usize>,
        mut tracker: Option<&mut RedactionTracker>,
    ) -> String {
        let mut shadows = Shadows::of(&out);

        // Tier 1 — Private keys: run first while their base64 body lines are
        // intact for the credential rules below to leave alone.
        let mut earlier_cuts: Vec<(usize, usize)> = Vec::new();
        for (pattern_index, pattern) in self.inner.patterns[..PRIVATE_KEY_TIER_END]
            .iter()
            .enumerate()
        {
            self.apply_sequential_pattern(
                &mut out,
                &mut boundaries,
                &mut earlier_cuts,
                &mut shadows,
                tracker.as_deref_mut(),
                pattern_index,
                pattern,
            );
        }

        // Tier 2 — Credential/token rules (`bearer_token` through
        // `url_credentials`, stopping before the first `password` rule):
        // collect all spans across the tier against the same snapshot and
        // merge overlapping matches before rewriting once. Rewriting sequentially would inject
        // `[` into a surrounding credential when an inner rule matches first
        // (e.g. `sk-…` inside `aim_…`, or `aim_…` inside `Bearer aim_…<tail>`),
        // breaking the outer rule and leaving prefix/suffix fragments in clear.
        let mut tier2_spans = Vec::new();
        let mut tier2_cuts = Vec::new();
        {
            let mut json_lines = JsonLines::new(&out);
            for (offset, pattern) in self.inner.patterns[PRIVATE_KEY_TIER_END..CREDENTIAL_TIER_END]
                .iter()
                .enumerate()
            {
                let pattern_index = PRIVATE_KEY_TIER_END + offset;
                let spans = self.pattern_spans(
                    &out,
                    &boundaries,
                    shadows.as_ref(),
                    &mut json_lines,
                    pattern_index,
                    pattern,
                    &mut tier2_cuts,
                );
                tier2_spans.extend(
                    spans
                        .into_iter()
                        .map(|(start, end)| (start, end, pattern_index, pattern.label)),
                );
            }
        }
        if !tier2_cuts.is_empty() {
            let mut cut_bounds: Vec<usize> = tier2_cuts
                .into_iter()
                .map(|(k, _)| k)
                .filter(|&k| k > 0 && k < out.len() && out.is_char_boundary(k))
                .collect();
            cut_bounds.sort_unstable();
            cut_bounds.dedup();
            if !cut_bounds.is_empty() {
                let mut more_cuts = Vec::new();
                for (offset, pattern) in self.inner.patterns
                    [PRIVATE_KEY_TIER_END..CREDENTIAL_TIER_END]
                    .iter()
                    .enumerate()
                {
                    let pattern_index = PRIVATE_KEY_TIER_END + offset;
                    let extra = self.boundary_view_spans(
                        &out,
                        &cut_bounds,
                        pattern_index,
                        pattern,
                        &mut more_cuts,
                    );
                    tier2_spans.extend(
                        extra
                            .into_iter()
                            .map(|(start, end)| (start, end, pattern_index, pattern.label)),
                    );
                }
                boundaries.extend(cut_bounds);
                boundaries.sort_unstable();
                boundaries.dedup();
            }
        }
        if !tier2_spans.is_empty() {
            out = redact_labeled_spans(
                &out,
                tier2_spans,
                &mut boundaries,
                None,
                tracker.as_deref_mut(),
            );
            // Dropped first, so two views of a large result never coexist.
            drop(shadows.take());
            shadows = Shadows::of(&out);
        }

        // Tier 3 — Structured password/key/header/env/path rules (the first
        // `password` rule onward): run sequentially on the Tier-2 output so a
        // key rule such as `auth_header` does not re-eat `[REDACTED:…]`.
        for (offset, pattern) in self.inner.patterns[CREDENTIAL_TIER_END..BUILTIN_PATTERNS.len()]
            .iter()
            .enumerate()
        {
            let pattern_index = CREDENTIAL_TIER_END + offset;
            self.apply_sequential_pattern(
                &mut out,
                &mut boundaries,
                &mut earlier_cuts,
                &mut shadows,
                tracker.as_deref_mut(),
                pattern_index,
                pattern,
            );
        }

        // Follow up on any glued key unlocked by a later Tier-3 rule whose own
        // rule already ran earlier (e.g. `OPENAI_API_KEY=…token: …`, or a
        // trailing `aws_key` ending right before a cut offset).
        if !earlier_cuts.is_empty() {
            self.resolve_earlier_cuts(
                &mut out,
                &mut boundaries,
                &mut earlier_cuts,
                &mut shadows,
                tracker.as_deref_mut(),
            );
        }

        // Tier 4 — Operator `extra_patterns`.
        for (offset, pattern) in self.inner.patterns[BUILTIN_PATTERNS.len()..]
            .iter()
            .enumerate()
        {
            let pattern_index = BUILTIN_PATTERNS.len() + offset;
            self.apply_sequential_pattern(
                &mut out,
                &mut boundaries,
                &mut earlier_cuts,
                &mut shadows,
                tracker.as_deref_mut(),
                pattern_index,
                pattern,
            );
        }

        out
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_sequential_pattern(
        &self,
        out: &mut String,
        boundaries: &mut Vec<usize>,
        earlier_cuts: &mut Vec<(usize, usize)>,
        shadows: &mut Option<Shadows>,
        tracker: Option<&mut RedactionTracker>,
        pattern_index: usize,
        pattern: &Pattern,
    ) {
        let mut json_lines = JsonLines::new(out);
        let mut discovered = Vec::new();
        let spans = self.pattern_spans(
            out,
            boundaries,
            shadows.as_ref(),
            &mut json_lines,
            pattern_index,
            pattern,
            &mut discovered,
        );
        for (k, target_idx) in discovered {
            if k >= out.len() || !out.is_char_boundary(k) {
                continue;
            }
            if target_idx < pattern_index {
                earlier_cuts.push((k, target_idx));
            } else if target_idx > pattern_index && target_idx < BUILTIN_PATTERNS.len() && k > 0 {
                boundaries.push(k);
            }
            // A cut after a dropped value can also restore a trailing `\b` for
            // an `aws_key` ending directly at `k` (`passphrase=AKIA…token: …`).
            if k >= 20
                && out.is_char_boundary(k - 20)
                && (out[k - 20..k].starts_with("AKIA") || out[k - 20..k].starts_with("ASIA"))
                && let Some(aws_idx) = self.inner.patterns[..CREDENTIAL_TIER_END]
                    .iter()
                    .position(|p| p.label == "aws_key")
            {
                earlier_cuts.push((k, aws_idx));
            }
        }
        if !boundaries.is_empty() {
            boundaries.sort_unstable();
            boundaries.dedup();
        }
        if spans.is_empty() {
            return;
        }
        *out = redact_labeled_spans(
            out,
            spans
                .into_iter()
                .map(|(start, end)| (start, end, 0, pattern.label))
                .collect(),
            boundaries,
            Some(earlier_cuts),
            tracker,
        );
        // Dropped first, so two views of a large result never coexist.
        drop(shadows.take());
        *shadows = Shadows::of(out);
    }

    /// Redact glued keys unlocked at cut offsets whose matching Tier-3 rule
    /// had already run earlier in the sequential pass. Each cut only queues
    /// strictly later offsets, so the loop finishes in linear total work.
    fn resolve_earlier_cuts(
        &self,
        out: &mut String,
        boundaries: &mut Vec<usize>,
        earlier_cuts: &mut Vec<(usize, usize)>,
        shadows: &mut Option<Shadows>,
        mut tracker: Option<&mut RedactionTracker>,
    ) {
        let mut rounds = 0;
        while !earlier_cuts.is_empty() && rounds < 32 {
            rounds += 1;
            let mut batch = std::mem::take(earlier_cuts);
            batch.sort_unstable();
            batch.dedup();
            let mut spans = Vec::new();
            let mut next_cuts = Vec::new();
            for (k, target_idx) in batch {
                if k >= out.len()
                    || !out.is_char_boundary(k)
                    || target_idx >= BUILTIN_PATTERNS.len()
                {
                    continue;
                }
                let pattern = &self.inner.patterns[target_idx];
                if pattern.label == "aws_key" {
                    let mut unused = Vec::new();
                    for (s, e) in
                        self.boundary_view_spans(out, &[k], target_idx, pattern, &mut unused)
                    {
                        spans.push((s, e, target_idx, pattern.label));
                    }
                    continue;
                }
                let Some(rule) = anchored_kv_rules()
                    .iter()
                    .find(|r| r.pattern_index == target_idx)
                else {
                    continue;
                };
                let off = if rule.keeps_quote {
                    0
                } else {
                    leading_key_quote_len(&out[k..])
                };
                let start_at = k + off;
                let slice = &out[start_at..];
                let found = if pattern.captures {
                    let Some(caps) = rule.re.captures(slice) else {
                        continue;
                    };
                    let Some(whole) = caps.get(0) else {
                        continue;
                    };
                    if let Some(value) = caps.name("value")
                        && is_placeholder_value(&slice[..value.start()], value.as_str())
                    {
                        continue;
                    }
                    let secret = caps.name("secret").unwrap_or(whole);
                    (
                        start_at,
                        start_at + whole.end(),
                        start_at + secret.start(),
                        start_at + secret.end(),
                        caps.name("value").map(|v| start_at + v.start()),
                    )
                } else {
                    let Some(m) = rule.re.find(slice) else {
                        continue;
                    };
                    (
                        start_at,
                        start_at + m.end(),
                        start_at + m.start(),
                        start_at + m.end(),
                        None,
                    )
                };
                let (ws, we, ss, se, vs) = found;
                let (trimmed, _) = self.trim_server_match(
                    out,
                    target_idx,
                    pattern,
                    ws,
                    we,
                    ss,
                    se,
                    vs,
                    &mut next_cuts,
                );
                for (s, e) in trimmed {
                    spans.push((s, e, target_idx, pattern.label));
                }
            }
            // Only keep cuts strictly to the right of already-queued offsets.
            next_cuts.retain(|&(k, idx)| k < out.len() && idx < BUILTIN_PATTERNS.len());
            if spans.is_empty() {
                break;
            }
            *out = redact_labeled_spans(
                out,
                spans,
                boundaries,
                Some(&mut next_cuts),
                tracker.as_deref_mut(),
            );
            drop(shadows.take());
            *shadows = Shadows::of(out);
            *earlier_cuts = next_cuts;
        }
    }

    /// Collect all non-allowlisted spans of `text` matched by `pattern`,
    /// combining the transport-decoded views with the plain-text pass (and
    /// control-strip boundary slices when `boundaries` is non-empty) while
    /// preserving JSON value boundaries on JSON lines.
    #[allow(clippy::too_many_arguments)]
    fn pattern_spans(
        &self,
        text: &str,
        boundaries: &[usize],
        shadows: Option<&Shadows>,
        json_lines: &mut JsonLines<'_>,
        pattern_index: usize,
        pattern: &Pattern,
        discovered_cuts: &mut Vec<(usize, usize)>,
    ) -> Vec<(usize, usize)> {
        let mut spans = self.spans(
            text,
            boundaries,
            shadows.map(|s| &s.fused),
            pattern_index,
            pattern,
            discovered_cuts,
        );
        if let Some(shadows) = shadows {
            if let Some(decoded_only) = shadows.decoded_only.as_ref() {
                spans.extend(self.spans(
                    text,
                    boundaries,
                    Some(decoded_only),
                    pattern_index,
                    pattern,
                    discovered_cuts,
                ));
            }
            let plain = self.spans(
                text,
                boundaries,
                None,
                pattern_index,
                pattern,
                discovered_cuts,
            );
            if !plain.is_empty() {
                let view = SortedSpans::new(&spans);
                let kept: Vec<_> = plain
                    .into_iter()
                    .flat_map(|span| {
                        let covered = view.overlapping(span);
                        if covered.is_empty() || !json_lines.contains(span.0) {
                            return vec![span];
                        }
                        // Only each view value's own tail grows; the
                        // view spans already cover the rest.
                        covered
                            .iter()
                            .map(|&(_, end)| (end, json_value_end(text, end).min(span.1)))
                            .filter(|&(start, end)| end > start)
                            .collect()
                    })
                    .collect();
                spans.extend(kept);
            }
        }
        spans
    }

    /// Scrub a JSON document: every string value and every object key, keeping
    /// its shape and non-string values so it still parses as the same
    /// structure.
    ///
    /// Several patterns recognise a secret only from its key and value
    /// together (`"password": "…"`), which a value scrubbed on its own never
    /// shows them. So each object entry with a string value is also scrubbed
    /// as its one-pair serialisation; when that redacts something more, the
    /// value is taken from the redacted pair. Keys that scrub to the same
    /// string are suffixed `#2`, `#3`, … so no value is dropped.
    #[must_use]
    pub fn scrub_json(&self, value: serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match value {
            Value::String(text) => Value::String(self.scrub(&text)),
            Value::Array(items) => Value::Array(
                items
                    .into_iter()
                    .map(|item| self.scrub_json(item))
                    .collect(),
            ),
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                for (key, item) in map {
                    let key = self.scrub(&key);
                    let item = match item {
                        Value::String(text) => {
                            Value::String(self.scrub_json_entry_value(&key, &text))
                        }
                        other => self.scrub_json(other),
                    };
                    let mut unique = key.clone();
                    let mut n = 1;
                    while out.contains_key(&unique) {
                        n += 1;
                        unique = format!("{key}#{n}");
                    }
                    out.insert(unique, item);
                }
                Value::Object(out)
            }
            other => other,
        }
    }

    /// The stored form of one object entry's string value: scrubbed alone,
    /// then redacted further when the `{key: value}` pair reveals more. `key`
    /// is already scrubbed, so a secret in the key itself cannot count against
    /// the value.
    fn scrub_json_entry_value(&self, key: &str, text: &str) -> String {
        let scrubbed = self.scrub(text);
        // An empty value holds no secret, but its pair can still match.
        if scrubbed.is_empty() {
            return scrubbed;
        }
        let pair = serde_json::json!({ key: &scrubbed }).to_string();
        let scrubbed_pair = self.scrub(&pair);
        if scrubbed_pair == pair {
            return scrubbed;
        }
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_str::<serde_json::Value>(&scrubbed_pair)
            && let Some(serde_json::Value::String(value)) = map.get(key)
        {
            return value.clone();
        }
        // Markers already in the key come first and do not describe the value.
        scrubbed_pair
            .match_indices("[REDACTED:")
            .nth(key.matches("[REDACTED:").count())
            .and_then(|(start, _)| {
                let rest = &scrubbed_pair[start..];
                rest.find(']').map(|end| rest[..=end].to_owned())
            })
            .unwrap_or_else(|| "[REDACTED:custom]".to_owned())
    }

    /// Whether `path` may be stored as a file index key: a valid key
    /// ([`crate::valid_file_path_key`]) that scrubbing leaves unchanged.
    /// Checked with a leading `/` because the credential-directory patterns
    /// need a separator before the directory, so `.ssh/config` at the
    /// checkout root would otherwise pass.
    #[must_use]
    pub fn admits_file_path(&self, path: &str) -> bool {
        let rooted = format!("/{path}");
        crate::valid_file_path_key(path) && self.scrub(&rooted) == rooted
    }

    /// Whether a wiki page path carries a credential, so a new page must not
    /// be created at it: a path cannot be redacted the way a body can, and it
    /// reaches rows, file names and git (#3279).
    ///
    /// The rules are the ones [`Self::scrub`] runs, `extra_patterns` and the
    /// allowlist included, but a page path is a name rather than text, so a
    /// few narrow rules apply:
    /// - The `ai_memory_key` rule (`aim_`/`ams_`/`amk_`) must match at a token
    ///   boundary: the start of the path or after a character that is not an
    ///   ASCII letter or digit. It is left-unanchored for text, which in a
    ///   snake_case name matches `claim_handoff_…` or `teams_should_…`
    ///   mid-word. The boundary is part of the searched pattern, so a real key
    ///   later in the same word (`teams_aim_…`) is still found. Every other
    ///   rule keeps its own anchor, so keys glued after a letter or digit
    ///   (`v2ghp_…`, `xAIza…`) are refused just as text scrub redacts them.
    /// - A token-prefix match (`sk-`, `ghp_`, `aim_`, …) made only of
    ///   lowercase letters, `-`, `_` and `.` is a word slug such as
    ///   `sk-learn-pipeline-tuning`. Issued keys mix in digits or capitals; the
    ///   rules that match a chosen password or a URL are not exempted. When a
    ///   slug-exempt match is skipped, scanning rewinds by a bounded overlap
    ///   window so a greedy slug cannot swallow the prefix of a following real
    ///   key (`ghp_aaaa…ghp_0123…`, `hvs.aaaa…-hvs.0123…`).
    /// - The `credential_path` rules are skipped. They mark where credentials
    ///   live on a filesystem (`/.ssh`, `/.aws`), which a page path such as
    ///   `ops/.aws-setup.md` names without carrying any secret.
    ///
    /// The path is checked across its raw, JSON-escape-decoded, control-stripped
    /// and invisible-free views, so a key hidden behind JSON escapes, split by
    /// an invisible or stripped character, or placed after a removed character
    /// is still caught.
    #[must_use]
    pub fn path_carries_credential(&self, path: &str) -> bool {
        let raw_shadows = Shadows::of(path);
        // A JSON escape such as `\u0000` or `\u001b[31m` decodes to a control
        // character only after `Shadows::of`; strip that decoded view too so
        // escaped controls cannot split a key in a raw bootstrap path.
        let decoded_stripped = raw_shadows
            .as_ref()
            .filter(|s| {
                s.fused
                    .text
                    .char_indices()
                    .any(|(offset, c)| is_stripped_control(c) || is_hidden_text_char(offset, c))
            })
            .map(|s| self.strip_control_with_boundaries(&s.fused.text));
        let (stripped, stripped_boundaries) = self.strip_control_with_boundaries(path);
        let stripped_shadows = (stripped != path).then(|| Shadows::of(&stripped)).flatten();
        let stripped_fused_bounds = stripped_shadows
            .as_ref()
            .map(|s| s.fused.map_boundaries(&stripped_boundaries))
            .unwrap_or_default();
        let stripped_dec_bounds = stripped_shadows
            .as_ref()
            .and_then(|s| s.decoded_only.as_ref())
            .map(|s| s.map_boundaries(&stripped_boundaries))
            .unwrap_or_default();

        // The invisible-free view without JSON decoding: decoding can glue a
        // key to the decoded character before it (`\u0041sk-…`), which this
        // view leaves as a non-letter.
        let invisible_free: String = stripped
            .chars()
            .filter(|c| !is_default_ignorable(*c))
            .collect();
        let candidates: [Option<(&str, &[usize])>; 8] = [
            Some((path, &[])),
            Some((invisible_free.as_str(), &[])),
            raw_shadows
                .as_ref()
                .map(|s| (s.fused.text.as_str(), &[][..])),
            raw_shadows
                .as_ref()
                .and_then(|s| s.decoded_only.as_ref())
                .map(|s| (s.text.as_str(), &[][..])),
            decoded_stripped
                .as_ref()
                .map(|(text, bounds)| (text.as_str(), bounds.as_slice())),
            Some((stripped.as_str(), stripped_boundaries.as_slice())),
            stripped_shadows
                .as_ref()
                .map(|s| (s.fused.text.as_str(), stripped_fused_bounds.as_slice())),
            stripped_shadows
                .as_ref()
                .and_then(|s| s.decoded_only.as_ref())
                .map(|s| (s.text.as_str(), stripped_dec_bounds.as_slice())),
        ];
        let mut views: Vec<(&str, &[usize])> = Vec::with_capacity(candidates.len());
        for (text, bounds) in candidates.into_iter().flatten() {
            if let Some((_, existing_bounds)) = views.iter_mut().find(|(v, _)| *v == text) {
                if existing_bounds.is_empty() && !bounds.is_empty() {
                    *existing_bounds = bounds;
                }
            } else {
                views.push((text, bounds));
            }
        }
        if self.folded_prefix_key_in(&views) {
            return true;
        }
        let own_key_path_re = self
            .inner
            .ai_memory_key_path_pattern
            .get_or_init(|| {
                self.inner
                    .patterns
                    .iter()
                    .find(|pattern| pattern.label == AI_MEMORY_KEY_LABEL)
                    .and_then(|pattern| {
                        Regex::new(&format!(
                            "(?:^|[^A-Za-z0-9])(?P<path_match>(?:{}))",
                            pattern.re.as_str()
                        ))
                        .ok()
                    })
            })
            .as_ref();
        self.inner
            .patterns
            .iter()
            .enumerate()
            .filter(|(_, pattern)| pattern.label != CREDENTIAL_PATH_LABEL)
            .any(|(index, pattern)| {
                let path_re = (pattern.label == AI_MEMORY_KEY_LABEL)
                    .then_some(own_key_path_re)
                    .flatten();
                let slug_exempt = (PRIVATE_KEY_TIER_END..CREDENTIAL_TIER_END).contains(&index)
                    && !CHOSEN_SECRET_LABELS.contains(&pattern.label);
                views.iter().any(|&(view, bounds)| {
                    self.pattern_matches_path_view(
                        view,
                        bounds,
                        index,
                        pattern,
                        path_re,
                        slug_exempt,
                    )
                })
            })
    }

    /// Whether a lowercased uppercase-prefix key (`akia…`, `aiza…`) sits in
    /// one of the page-path `views`. Matched case-insensitively after a token
    /// boundary and with the rule's own anchors; a match needs a digit, as
    /// issued keys almost always have and word slugs do not, and the allowlist
    /// still exempts it.
    fn folded_prefix_key_in(&self, views: &[(&str, &[usize])]) -> bool {
        let patterns = self.inner.folded_prefix_patterns.get_or_init(|| {
            BUILTIN_PATTERNS
                .iter()
                .filter(|(pattern, label)| {
                    FOLDED_PREFIX_KEYS
                        .iter()
                        .any(|(key_label, prefix)| key_label == label && pattern.contains(prefix))
                })
                .filter_map(|(pattern, label)| {
                    // A rule with its own left anchor keeps it; the rest get
                    // a token boundary.
                    let anchor = if pattern.starts_with("(?:") {
                        ""
                    } else {
                        "(?:^|[^A-Za-z0-9])"
                    };
                    Regex::new(&format!("(?i:{anchor}(?:{pattern}))"))
                        .ok()
                        .map(|re| (*label, re))
                })
                .collect()
        });
        patterns.iter().any(|(label, re)| {
            views.iter().any(|(view, _)| {
                re.captures_iter(view).any(|caps| {
                    caps.name("secret")
                        .or_else(|| caps.get(0))
                        .is_some_and(|m| {
                            let text = m.as_str();
                            text.bytes().any(|b| b.is_ascii_digit())
                                && !self.allowlisted(label, text)
                        })
                })
            })
        })
    }

    /// Whether `pattern` (or its token-boundary `path_re` variant) finds a
    /// non-exempt credential anywhere in `view`, honoring stripped control
    /// `boundaries` when present.
    fn pattern_matches_path_view(
        &self,
        view: &str,
        boundaries: &[usize],
        pattern_index: usize,
        pattern: &Pattern,
        path_re: Option<&Regex>,
        slug_exempt: bool,
    ) -> bool {
        let re = path_re.unwrap_or(&pattern.re);
        let use_captures = path_re.is_some() || pattern.captures;
        let mut pos = 0;
        while pos < view.len() {
            let (whole, matched) = if use_captures {
                let Some(caps) = re.captures_at(view, pos) else {
                    break;
                };
                let Some(whole) = caps.get(0) else {
                    break;
                };
                if path_re.is_none()
                    && let Some(value) = caps.name("value")
                    && is_placeholder_value(&view[whole.start()..value.start()], value.as_str())
                {
                    pos = whole.end().max(next_char_boundary(view, whole.start()));
                    continue;
                }
                let matched = if path_re.is_some() {
                    caps.name("path_match").unwrap_or(whole)
                } else {
                    caps.name("secret").unwrap_or(whole)
                };
                (whole, matched)
            } else {
                let Some(m) = re.find_at(view, pos) else {
                    break;
                };
                (m, m)
            };
            let text = matched.as_str();
            let exempt =
                self.allowlisted(pattern.label, text) || (slug_exempt && is_word_slug(text));
            if !exempt {
                return true;
            }
            let min_next = next_char_boundary(view, whole.start());
            pos = if slug_exempt {
                view.floor_char_boundary(matched.end().saturating_sub(SLUG_OVERLAP_BACKTRACK))
                    .max(min_next)
            } else {
                whole.end().max(min_next)
            };
        }
        if boundaries.is_empty() {
            return false;
        }
        if let Some(path_re) = path_re {
            return boundaries.iter().any(|&b| {
                (view[b..].starts_with("aim_")
                    || view[b..].starts_with("ams_")
                    || view[b..].starts_with("amk_"))
                    && path_re
                        .captures(&view[b..])
                        .filter(|caps| caps.get(0).is_some_and(|w| w.start() == 0))
                        .and_then(|caps| caps.name("path_match"))
                        .is_some_and(|m| {
                            let text = m.as_str();
                            !(self.allowlisted(pattern.label, text)
                                || (slug_exempt && is_word_slug(text)))
                        })
            });
        }
        let mut unused_cuts = Vec::new();
        self.boundary_view_spans(view, boundaries, pattern_index, pattern, &mut unused_cuts)
            .into_iter()
            .any(|(start, end)| !(slug_exempt && is_word_slug(&view[start..end])))
    }

    /// Lazily compile start-anchored (`\A(?:…)`) variants of patterns that can
    /// start at a stripped control boundary.
    fn anchored_pattern(&self, pattern_index: usize) -> Option<&Regex> {
        let anchored = self.inner.anchored_patterns.get_or_init(|| {
            self.inner
                .patterns
                .iter()
                .map(|pattern| {
                    matches!(
                        pattern.boundary_mode,
                        BoundaryMode::LeftAnchored
                            | BoundaryMode::AsciiRunStart
                            | BoundaryMode::AlphaEnvKey
                            | BoundaryMode::UppercaseEnvKey
                            | BoundaryMode::WordBounded
                    )
                    .then(|| Regex::new(&format!(r"\A(?:{})", pattern.re.as_str())).ok())
                    .flatten()
                })
                .collect()
        });
        anchored.get(pattern_index).and_then(Option::as_ref)
    }

    /// Run `re` on `slice`, distinguishing no match from an allowlisted or
    /// placeholder match so boundary callers can advance past exempt spans
    /// without quadratic rescanning.
    fn match_slice(&self, slice: &str, re: &Regex, pattern: &Pattern) -> SliceMatch {
        let (whole_end, matched, value_start) = if pattern.captures {
            let Some(caps) = re.captures(slice) else {
                return SliceMatch::None;
            };
            let Some(whole) = caps.get(0) else {
                return SliceMatch::None;
            };
            let value_start = caps.name("value").map(|v| v.start());
            if let Some(value) = caps.name("value")
                && is_placeholder_value(&slice[whole.start()..value.start()], value.as_str())
            {
                return SliceMatch::Exempt {
                    whole_end: whole.end(),
                };
            }
            (
                whole.end(),
                caps.name("secret").unwrap_or(whole),
                value_start,
            )
        } else {
            let Some(m) = re.find(slice) else {
                return SliceMatch::None;
            };
            (m.end(), m, None)
        };
        if self.allowlisted(pattern.label, matched.as_str()) {
            SliceMatch::Exempt { whole_end }
        } else {
            SliceMatch::Matched {
                start: matched.start(),
                end: matched.end(),
                whole_end,
                value_start,
            }
        }
    }

    /// [`BoundaryMode::SplitLead`] boundary matches: the same spans the
    /// [`BoundaryMode::LeftAnchored`] loop finds by running the whole pattern
    /// anchored at every boundary, in linear time. One unanchored search of
    /// the assertion-free remainder from a boundary finds the next position
    /// where it matches at all, which answers every boundary before that
    /// position at once; if it finds nothing, no later boundary can match.
    /// Only a boundary inside a match found that way needs its own anchored
    /// attempt, and there the old loop made the same one.
    fn split_boundary_spans(
        &self,
        view: &str,
        boundaries: &[usize],
        pattern: &Pattern,
        split: &SplitPattern,
        out: &mut Vec<(usize, usize)>,
    ) {
        // Result of the last unanchored search: the boundary it started from,
        // and the leftmost match at or after it.
        let mut next: Option<(usize, Option<(usize, usize)>)> = None;
        let mut idx = 0;
        while idx < boundaries.len() {
            let b = boundaries[idx];
            if split
                .lead
                .as_ref()
                .is_some_and(|lead| !lead.is_match(&view[b..]))
            {
                idx += 1;
                continue;
            }
            let end = match next {
                Some((from, None)) if from <= b => break,
                Some((from, Some((start, end)))) if from <= b && b <= start => {
                    (b == start).then_some(end)
                }
                Some((_, Some((_, end)))) if b < end => {
                    split.rest_anchored.find(&view[b..]).map(|m| b + m.end())
                }
                _ => {
                    let found = split
                        .rest
                        .find(&view[b..])
                        .map(|m| (b + m.start(), b + m.end()));
                    next = Some((b, found));
                    match found {
                        None => break,
                        Some((start, end)) => (b == start).then_some(end),
                    }
                }
            };
            idx += 1;
            let Some(end) = end else {
                continue;
            };
            if !self.allowlisted(pattern.label, &view[b..end]) {
                out.push((b, end));
            }
            let skip_before = end.saturating_sub(SLUG_OVERLAP_BACKTRACK);
            while idx < boundaries.len() && boundaries[idx] < skip_before {
                idx += 1;
            }
        }
    }

    /// Matches in `view` that only become visible when stripped control
    /// `boundaries` act as start-of-string (`^` / `\b`) or end-of-string
    /// (`$` / `\b`) anchors. Never injects synthetic characters into `view`,
    /// so interior stripped characters neither split a secret nor inflate value
    /// lengths past a rule's minimum floor.
    fn boundary_view_spans(
        &self,
        view: &str,
        boundaries: &[usize],
        pattern_index: usize,
        pattern: &Pattern,
        view_cuts: &mut Vec<(usize, usize)>,
    ) -> Vec<(usize, usize)> {
        if boundaries.is_empty() || pattern.boundary_mode == BoundaryMode::None {
            return Vec::new();
        }
        let mut out = Vec::new();
        match pattern.boundary_mode {
            BoundaryMode::None => {}
            BoundaryMode::SplitLead => {
                if let Some(split) = pattern.split.as_deref() {
                    self.split_boundary_spans(view, boundaries, pattern, split, &mut out);
                }
            }
            BoundaryMode::LeftAnchored => {
                let Some(anchored) = self.anchored_pattern(pattern_index) else {
                    return out;
                };
                let is_curl =
                    pattern.label == "cli_password" && pattern.re.as_str().starts_with(r"\bcurl");
                let mut idx = 0;
                while idx < boundaries.len() {
                    let b = boundaries[idx];
                    if is_curl {
                        if !view[b..].starts_with("curl") {
                            idx += 1;
                            continue;
                        }
                        let cmd_end = curl_command_end(view, b);
                        let seg = &view[b..cmd_end];
                        let advance_to = if seg.contains(':') {
                            match self.match_slice(seg, anchored, pattern) {
                                SliceMatch::Matched {
                                    start,
                                    end,
                                    whole_end,
                                    value_start,
                                } => {
                                    let (mut trimmed, cut) = self.trim_server_match(
                                        view,
                                        pattern_index,
                                        pattern,
                                        b,
                                        b + whole_end,
                                        b + start,
                                        b + end,
                                        value_start.map(|v| b + v),
                                        view_cuts,
                                    );
                                    out.append(&mut trimmed);
                                    cut.unwrap_or(b + whole_end)
                                }
                                SliceMatch::Exempt { whole_end } => b + whole_end,
                                SliceMatch::None => cmd_end,
                            }
                        } else {
                            cmd_end
                        };
                        idx += 1;
                        while idx < boundaries.len() && boundaries[idx] < advance_to {
                            idx += 1;
                        }
                        continue;
                    }
                    match self.match_slice(&view[b..], anchored, pattern) {
                        SliceMatch::Matched {
                            start,
                            end,
                            whole_end,
                            value_start,
                        } => {
                            let (mut trimmed, cut) = self.trim_server_match(
                                view,
                                pattern_index,
                                pattern,
                                b,
                                b + whole_end,
                                b + start,
                                b + end,
                                value_start.map(|v| b + v),
                                view_cuts,
                            );
                            out.append(&mut trimmed);
                            // Keep boundaries inside the trailing overlap
                            // window so a slug-exempt path match cannot skip
                            // over a following key's boundary.
                            let skip_before = cut
                                .unwrap_or(b + whole_end)
                                .saturating_sub(SLUG_OVERLAP_BACKTRACK);
                            idx += 1;
                            while idx < boundaries.len() && boundaries[idx] < skip_before {
                                idx += 1;
                            }
                        }
                        SliceMatch::Exempt { whole_end } => {
                            let skip_before =
                                (b + whole_end).saturating_sub(SLUG_OVERLAP_BACKTRACK);
                            idx += 1;
                            while idx < boundaries.len() && boundaries[idx] < skip_before {
                                idx += 1;
                            }
                        }
                        SliceMatch::None => idx += 1,
                    }
                }
            }
            BoundaryMode::AsciiRunStart => {
                let Some(anchored) = self.anchored_pattern(pattern_index) else {
                    return out;
                };
                let bytes = view.as_bytes();
                let mut idx = 0;
                while idx < boundaries.len() {
                    let b = boundaries[idx];
                    // Only a non-ASCII `\w` char before an ASCII identifier run
                    // suppresses `\b` for `(?i)\b[A-Za-z0-9_-]*…` rules; an
                    // ASCII char either joined the run or was already `\W`.
                    let prev_non_ascii =
                        view[..b].chars().next_back().is_some_and(|c| !c.is_ascii());
                    if prev_non_ascii
                        && bytes.get(b).is_some_and(|&ch| {
                            ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-')
                        })
                    {
                        let mut run_end = b;
                        while bytes.get(run_end).is_some_and(|&ch| {
                            ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-')
                        }) {
                            run_end += 1;
                        }
                        if starts_with_key_delimiter(&view[run_end..]) {
                            let advance_to = match self.match_slice(&view[b..], anchored, pattern) {
                                SliceMatch::Matched {
                                    start,
                                    end,
                                    whole_end,
                                    value_start,
                                } => {
                                    let (mut trimmed, cut) = self.trim_server_match(
                                        view,
                                        pattern_index,
                                        pattern,
                                        b,
                                        b + whole_end,
                                        b + start,
                                        b + end,
                                        value_start.map(|v| b + v),
                                        view_cuts,
                                    );
                                    out.append(&mut trimmed);
                                    cut.unwrap_or(b + whole_end)
                                }
                                SliceMatch::Exempt { whole_end } => b + whole_end,
                                SliceMatch::None => run_end,
                            };
                            idx += 1;
                            while idx < boundaries.len() && boundaries[idx] < advance_to {
                                idx += 1;
                            }
                            continue;
                        }
                    }
                    idx += 1;
                }
            }
            BoundaryMode::AlphaEnvKey => {
                let Some(anchored) = self.anchored_pattern(pattern_index) else {
                    return out;
                };
                let bytes = view.as_bytes();
                let mut idx = 0;
                while idx < boundaries.len() {
                    let b = boundaries[idx];
                    if !bytes.get(b).is_some_and(u8::is_ascii_alphabetic) {
                        idx += 1;
                        continue;
                    }
                    let mut run_end = b;
                    while bytes
                        .get(run_end)
                        .is_some_and(|&ch| ch.is_ascii_alphanumeric() || ch == b'_')
                    {
                        run_end += 1;
                    }
                    if !starts_with_key_delimiter(&view[run_end..]) {
                        while idx < boundaries.len() && boundaries[idx] < run_end {
                            idx += 1;
                        }
                        continue;
                    }
                    let advance_to = match self.match_slice(&view[b..], anchored, pattern) {
                        SliceMatch::Matched {
                            start,
                            end,
                            whole_end,
                            value_start,
                        } => {
                            let (mut trimmed, cut) = self.trim_server_match(
                                view,
                                pattern_index,
                                pattern,
                                b,
                                b + whole_end,
                                b + start,
                                b + end,
                                value_start.map(|v| b + v),
                                view_cuts,
                            );
                            out.append(&mut trimmed);
                            cut.unwrap_or(b + whole_end)
                        }
                        SliceMatch::Exempt { whole_end } => b + whole_end,
                        SliceMatch::None => run_end,
                    };
                    idx += 1;
                    while idx < boundaries.len() && boundaries[idx] < advance_to {
                        idx += 1;
                    }
                }
            }
            BoundaryMode::UppercaseEnvKey => {
                let Some(anchored) = self.anchored_pattern(pattern_index) else {
                    return out;
                };
                let bytes = view.as_bytes();
                let mut idx = 0;
                while idx < boundaries.len() {
                    let b = boundaries[idx];
                    if !bytes.get(b).is_some_and(u8::is_ascii_uppercase) {
                        idx += 1;
                        continue;
                    }
                    let mut run_end = b;
                    while bytes.get(run_end).is_some_and(|&ch| {
                        ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == b'_'
                    }) {
                        run_end += 1;
                    }
                    // Skip the entire maximal uppercase run in O(1) when it is
                    // not followed by an assignment delimiter (`=`/`:`),
                    // keeping adversarial `"A\x1b[0m".repeat(N)` strictly O(N).
                    if !starts_with_key_delimiter(&view[run_end..]) {
                        while idx < boundaries.len() && boundaries[idx] < run_end {
                            idx += 1;
                        }
                        continue;
                    }
                    // Probe at most two positions in this run: the first
                    // uppercase boundary `b` (covers `*_PASS`/`*_PWD`/`*_KEY_ID`
                    // and `SECRET` starting here) and `run_end - 6` when the
                    // run ends with `SECRET` (`FOO\x1b[31mSECRET=…`).
                    let mut candidates = [Some(b), None];
                    if view[b..run_end].ends_with("SECRET") {
                        let secret_start = run_end - "SECRET".len();
                        if secret_start > b && boundaries.binary_search(&secret_start).is_ok() {
                            candidates[1] = Some(secret_start);
                        }
                    }
                    let mut matched_end = None;
                    for start in candidates.into_iter().flatten() {
                        match self.match_slice(&view[start..], anchored, pattern) {
                            SliceMatch::Matched {
                                start: s,
                                end: e,
                                whole_end,
                                value_start,
                            } => {
                                let (mut trimmed, cut) = self.trim_server_match(
                                    view,
                                    pattern_index,
                                    pattern,
                                    start,
                                    start + whole_end,
                                    start + s,
                                    start + e,
                                    value_start.map(|v| start + v),
                                    view_cuts,
                                );
                                out.append(&mut trimmed);
                                matched_end = Some(cut.unwrap_or(start + whole_end));
                                break;
                            }
                            SliceMatch::Exempt { whole_end } => {
                                matched_end = Some(start + whole_end);
                                break;
                            }
                            SliceMatch::None => {}
                        }
                    }
                    let advance_to = matched_end.unwrap_or(run_end);
                    idx += 1;
                    while idx < boundaries.len() && boundaries[idx] < advance_to {
                        idx += 1;
                    }
                }
            }
            BoundaryMode::WordBounded => {
                let Some(anchored) = self.anchored_pattern(pattern_index) else {
                    return out;
                };
                let bytes = view.as_bytes();
                let is_aws = pattern.label == "aws_key";
                let mut tg_non_ascii_from = 0;
                for &b in boundaries {
                    // 1. Token starting at boundary `b` (with optional trailing
                    //    boundary at the exact fixed-length end).
                    if is_aws {
                        if view[b..].starts_with("AKIA") || view[b..].starts_with("ASIA") {
                            match self.match_slice(&view[b..], anchored, pattern) {
                                SliceMatch::Matched { start, end, .. } => {
                                    out.push((b + start, b + end));
                                }
                                SliceMatch::None => {
                                    let end = b + 20;
                                    if end <= view.len()
                                        && view.is_char_boundary(end)
                                        && boundaries.binary_search(&end).is_ok()
                                        && let SliceMatch::Matched { start, end, .. } =
                                            self.match_slice(&view[b..end], anchored, pattern)
                                    {
                                        out.push((b + start, b + end));
                                    }
                                }
                                SliceMatch::Exempt { .. } => {}
                            }
                        }
                    } else if let Some(colon_rel) = telegram_colon_offset(&view[b..]) {
                        match self.match_slice(&view[b..], anchored, pattern) {
                            SliceMatch::Matched { start, end, .. } => {
                                out.push((b + start, b + end));
                            }
                            SliceMatch::None => {
                                // Fixed-length branch is strictly 34 or 35
                                // token chars after `:` (at most 2 offsets).
                                for tail_len in [35usize, 34] {
                                    let end = b + colon_rel + 1 + tail_len;
                                    if end <= view.len()
                                        && view.is_char_boundary(end)
                                        && boundaries.binary_search(&end).is_ok()
                                        && let SliceMatch::Matched { start, end, .. } =
                                            self.match_slice(&view[b..end], anchored, pattern)
                                    {
                                        out.push((b + start, b + end));
                                        break;
                                    }
                                }
                            }
                            SliceMatch::Exempt { .. } => {}
                        }
                    }
                    // 2. Token ending at trailing boundary `b` (started at a
                    //    normal `\b` or `%XX` before `b`). Keep one preceding
                    //    char inside the slice so an unseparated word char
                    //    still blocks `\b`.
                    if is_aws {
                        if b >= 20 && view.is_char_boundary(b - 20) {
                            let key_start = b - 20;
                            if view[key_start..b].starts_with("AKIA")
                                || view[key_start..b].starts_with("ASIA")
                            {
                                let prefix_start =
                                    if key_start >= 3 && view.as_bytes()[key_start - 3] == b'%' {
                                        prev_char_boundary(view, key_start - 3)
                                    } else {
                                        prev_char_boundary(view, key_start)
                                    };
                                if let SliceMatch::Matched { start, end, .. } =
                                    self.match_slice(&view[prefix_start..b], &pattern.re, pattern)
                                    && prefix_start + end == b
                                {
                                    out.push((prefix_start + start, b));
                                }
                            }
                        }
                    } else {
                        // Fixed-length Telegram branch (`34..=35` chars after
                        // `:`) can only end at `b` when `:` sits at `b - 36` or
                        // `b - 35` (O(1) check).
                        let mut matched_fixed = false;
                        for tail_len in [35usize, 34] {
                            let Some(colon) = b.checked_sub(tail_len + 1) else {
                                continue;
                            };
                            if bytes.get(colon) != Some(&b':') {
                                continue;
                            }
                            let mut digit_start = colon;
                            while digit_start > 0
                                && colon - digit_start < 10
                                && bytes[digit_start - 1].is_ascii_digit()
                            {
                                digit_start -= 1;
                            }
                            if !(6..=10).contains(&(colon - digit_start)) {
                                continue;
                            }
                            let slice_start = prev_char_boundary(view, digit_start);
                            if let SliceMatch::Matched { start, end, .. } =
                                self.match_slice(&view[slice_start..b], &pattern.re, pattern)
                                && slice_start + end == b
                            {
                                out.push((slice_start + start, b));
                                matched_fixed = true;
                                break;
                            }
                        }
                        // Open-ended `AA…` branch only loses `\b` at `b` when
                        // a non-ASCII `\w` char follows `b` (ASCII token chars
                        // are already consumed by the open-ended branch).
                        if !matched_fixed
                            && bytes.get(b).is_some_and(|ch| !ch.is_ascii())
                            && b > tg_non_ascii_from
                        {
                            let mut token_start = b;
                            while token_start > tg_non_ascii_from
                                && (bytes[token_start - 1].is_ascii_alphanumeric()
                                    || matches!(bytes[token_start - 1], b'_' | b'-' | b':'))
                            {
                                token_start -= 1;
                            }
                            if token_start < b && view[token_start..b].contains(':') {
                                let slice_start = prev_char_boundary(view, token_start);
                                if let SliceMatch::Matched { start, end, .. } =
                                    self.match_slice(&view[slice_start..b], &pattern.re, pattern)
                                    && slice_start + end == b
                                {
                                    out.push((slice_start + start, b));
                                }
                            }
                            tg_non_ascii_from = b;
                        }
                    }
                }
            }
            BoundaryMode::RightQuoteDelimited => {
                let mut scan_from = 0;
                // The current line's start is tracked incrementally: searching
                // back from `scan_from` at every boundary is quadratic on a
                // long line full of quote boundaries (`a"\x1b[0m` repeated).
                let mut nl_cursor = 0;
                let mut last_line_start = 0;
                for &b in boundaries {
                    let Some(&quote) = view.as_bytes()[..b].last() else {
                        continue;
                    };
                    if !matches!(quote, b'"' | b'\'') {
                        continue;
                    }
                    if b > nl_cursor {
                        if let Some(nl) = view[nl_cursor..b].rfind('\n') {
                            last_line_start = nl_cursor + nl + 1;
                        }
                        nl_cursor = b;
                    }
                    let line_start = last_line_start.max(scan_from);
                    let window_start = quoted_password_window_start(view, line_start, b, quote);
                    let mut matched_any = false;
                    for caps in pattern.re.captures_iter(&view[window_start..b]) {
                        let Some(whole) = caps.get(0) else {
                            continue;
                        };
                        if let Some(value) = caps.name("value")
                            && is_placeholder_value(
                                &view[window_start + whole.start()..window_start + value.start()],
                                value.as_str(),
                            )
                        {
                            continue;
                        }
                        let matched = caps.name("secret").unwrap_or(whole);
                        if !self.allowlisted(pattern.label, matched.as_str()) {
                            out.push((
                                window_start + matched.start(),
                                window_start + matched.end(),
                            ));
                            matched_any = true;
                        }
                    }
                    // Only advance `scan_from` on an actual closing-quote
                    // match so an opening quote (`password="\x1b[31m…`) never
                    // trims away its `password=` key before the closing quote.
                    if matched_any {
                        scan_from = b;
                    }
                }
            }
            BoundaryMode::RightLineEnd => {
                if !view.contains("-----BEGIN ") {
                    return out;
                }
                const HEADER: &str = "-----BEGIN ";
                let bytes = view.as_bytes();
                let mut scan_from = 0;
                // The latest header is found incrementally (each byte searched
                // once, plus a header-length overlap), and a header whose
                // block failed to match is not retried: a later boundary only
                // adds lines after the one that already failed, so it fails
                // too. Re-searching and re-matching from the header at every
                // boundary is quadratic on one long truncated block.
                let mut header_cursor: usize = 0;
                let mut last_header: Option<usize> = None;
                let mut dead_header: Option<usize> = None;
                for &b in boundaries {
                    if b <= scan_from {
                        continue;
                    }
                    // If `view[b]` is a base64 char, the line continues across
                    // `b` without breaking `(?m:$)`; only a non-base64 char
                    // glued to the end of a base64 line needs a boundary cut.
                    if bytes.get(b).is_some_and(|&ch| {
                        ch.is_ascii_alphanumeric()
                            || matches!(ch, b'+' | b'/' | b'=' | b' ' | b'\t')
                    }) {
                        continue;
                    }
                    if !ends_with_pem_body_line(view, b) {
                        continue;
                    }
                    let from =
                        view.floor_char_boundary(header_cursor.saturating_sub(HEADER.len() - 1));
                    if let Some(rel) = view[from..b].rfind(HEADER) {
                        last_header = Some(from + rel);
                    }
                    header_cursor = b;
                    let Some(begin) = last_header.filter(|&begin| begin >= scan_from) else {
                        continue;
                    };
                    if dead_header == Some(begin) {
                        continue;
                    }
                    match self.match_slice(&view[begin..b], &pattern.re, pattern) {
                        SliceMatch::Matched { start, end, .. } => {
                            out.push((begin + start, begin + end));
                            scan_from = b;
                        }
                        SliceMatch::Exempt { .. } => scan_from = b,
                        SliceMatch::None => dead_header = Some(begin),
                    }
                }
            }
        }
        out
    }

    /// Whether `slice` begins with any built-in Tier-3 key/value secret (or an
    /// existing redaction marker under a recognised key). Returns
    /// `(pattern_index, whole_end)`, using `usize::MAX` for an already-redacted
    /// or allowlisted second key so the first key still stops before it.
    fn match_server_embedded_key(&self, slice: &str) -> Option<(usize, usize)> {
        if let Some(marker_end) = embedded_redacted_marker_end(slice) {
            return Some((usize::MAX, marker_end));
        }
        let inner_off = leading_key_quote_len(slice);
        let inner = &slice[inner_off..];
        let first_inner = inner.as_bytes().first().copied();
        let first_slice = slice.as_bytes().first().copied();
        for rule in anchored_kv_rules() {
            if rule.requires_auth_prefix {
                if !matches!(first_slice, Some(b'_' | b'"' | b'\'' | b'\\')) {
                    continue;
                }
            } else if rule.requires_bearer_prefix {
                if inner.len() < 6 || !inner.as_bytes()[..6].eq_ignore_ascii_case(b"bearer") {
                    continue;
                }
            } else {
                if rule.uppercase_only && !first_inner.is_some_and(|b| b.is_ascii_uppercase()) {
                    continue;
                }
                if rule.requires_token_prefix
                    && (inner.len() < 5 || !inner.as_bytes()[..5].eq_ignore_ascii_case(b"token"))
                {
                    continue;
                }
                if rule.requires_skb_prefix
                    && (inner.len() < 15
                        || !inner.as_bytes()[..15].eq_ignore_ascii_case(b"secret_key_base"))
                {
                    continue;
                }
            }
            let off = if rule.keeps_quote { 0 } else { inner_off };
            let pat = &self.inner.patterns[rule.pattern_index];
            match self.match_slice(&slice[off..], &rule.re, pat) {
                SliceMatch::Matched { whole_end, .. } => {
                    return Some((rule.pattern_index, off + whole_end));
                }
                SliceMatch::Exempt { whole_end } => {
                    return Some((usize::MAX, off + whole_end));
                }
                SliceMatch::None => {}
            }
        }
        None
    }

    /// Re-verify a shortened server match on `view[whole_start..cut]`.
    fn reverify_server_prefix(
        &self,
        view: &str,
        pattern: &Pattern,
        whole_start: usize,
        cut: usize,
    ) -> Option<(usize, usize)> {
        if cut <= whole_start {
            return None;
        }
        let prefix = &view[whole_start..cut];
        match self.match_slice(prefix, &pattern.re, pattern) {
            SliceMatch::Matched { start, end, .. } if start == 0 => {
                Some((whole_start + start, whole_start + end))
            }
            SliceMatch::Matched { start, end, .. } if pattern.captures => {
                // `secret` capture can start past `whole_start` (e.g.
                // `--password=…`, `passphrase: …`, `.netrc`).
                Some((whole_start + start, whole_start + end))
            }
            _ => None,
        }
    }

    /// Trim a server match if its unquoted value or open-ended token tail ran
    /// straight into another recognised key (#3353). Returns the redacted
    /// spans for `pattern` and an optional resume offset strictly past
    /// `whole_start` when a same-pattern key extends past `whole_end`.
    #[allow(clippy::too_many_arguments)]
    fn trim_server_match(
        &self,
        view: &str,
        pattern_index: usize,
        pattern: &Pattern,
        whole_start: usize,
        whole_end: usize,
        secret_start: usize,
        secret_end: usize,
        value_start: Option<usize>,
        view_cuts: &mut Vec<(usize, usize)>,
    ) -> (Vec<(usize, usize)>, Option<usize>) {
        match pattern.trim {
            EmbeddedKeyTrim::None => {
                let spans = if self.allowlisted(pattern.label, &view[secret_start..secret_end]) {
                    Vec::new()
                } else {
                    vec![(secret_start, secret_end)]
                };
                (spans, None)
            }
            EmbeddedKeyTrim::TrailingKeyAtEnd => {
                if secret_end < view.len() && starts_with_key_delimiter(&view[secret_end..]) {
                    let closing_quote = closing_quote_before_delim(&view[secret_end..]);
                    for k in
                        embedded_key_starts_before(view, secret_start, secret_end, closing_quote)
                            .into_iter()
                            .flatten()
                    {
                        if k > secret_start
                            && k < secret_end
                            && let Some((target_idx, _)) =
                                self.match_server_embedded_key(&view[k..])
                        {
                            view_cuts.push((k, target_idx));
                            let spans = self
                                .reverify_server_prefix(view, pattern, whole_start, k)
                                .into_iter()
                                .collect();
                            return (spans, Some(k));
                        }
                    }
                }
                let spans = if self.allowlisted(pattern.label, &view[secret_start..secret_end]) {
                    Vec::new()
                } else {
                    vec![(secret_start, secret_end)]
                };
                (spans, None)
            }
            EmbeddedKeyTrim::UnquotedValue => {
                let Some(scan_start) = server_unquoted_scan_start(
                    view,
                    pattern,
                    whole_start,
                    whole_end,
                    secret_start,
                    value_start,
                ) else {
                    let spans = if self.allowlisted(pattern.label, &view[secret_start..secret_end])
                    {
                        Vec::new()
                    } else {
                        vec![(secret_start, secret_end)]
                    };
                    return (spans, None);
                };
                let sites = find_embedded_key_sites(view, scan_start, secret_end, true);
                if sites.is_empty() {
                    let spans = if self.allowlisted(pattern.label, &view[secret_start..secret_end])
                    {
                        Vec::new()
                    } else {
                        vec![(secret_start, secret_end)]
                    };
                    return (spans, None);
                }
                let mut emitted = Vec::new();
                let mut right_end = secret_end;
                let mut resume_at = None;
                for i in (0..sites.len()).rev() {
                    let is_last = i + 1 == sites.len();
                    let limit = if is_last {
                        view.len()
                    } else {
                        right_end
                            .min(view.ceil_char_boundary(sites[i + 1].delim_pos.saturating_add(64)))
                    };
                    for k in sites[i].starts.into_iter().flatten() {
                        if k < scan_start || k >= right_end {
                            continue;
                        }
                        let Some((target_idx, m_end)) =
                            self.match_server_embedded_key(&view[k..limit])
                        else {
                            continue;
                        };
                        if is_last && k + m_end > whole_end {
                            right_end = k;
                            if target_idx == pattern_index {
                                resume_at = Some(k);
                            } else {
                                view_cuts.push((k, target_idx));
                            }
                        } else {
                            if target_idx == pattern_index {
                                if let Some(span) =
                                    self.reverify_server_prefix(view, pattern, k, right_end)
                                {
                                    emitted.push(span);
                                }
                            } else {
                                view_cuts.push((k, target_idx));
                            }
                            right_end = k;
                        }
                        break;
                    }
                }
                if right_end == secret_end {
                    let spans = if self.allowlisted(pattern.label, &view[secret_start..secret_end])
                    {
                        Vec::new()
                    } else {
                        vec![(secret_start, secret_end)]
                    };
                    return (spans, None);
                }
                if let Some(head) =
                    self.reverify_server_prefix(view, pattern, whole_start, right_end)
                {
                    emitted.push(head);
                } else if right_end >= scan_start + 20
                    && view.is_char_boundary(scan_start + 20)
                    && (view[scan_start..scan_start + 20].starts_with("AKIA")
                        || view[scan_start..scan_start + 20].starts_with("ASIA"))
                    && let Some(aws_idx) = self.inner.patterns[..CREDENTIAL_TIER_END]
                        .iter()
                        .position(|p| p.label == "aws_key")
                {
                    view_cuts.push((scan_start + 20, aws_idx));
                }
                emitted.reverse();
                (emitted, resume_at)
            }
        }
    }

    /// The spans of `text` one pattern matches, allowlisted matches left out:
    /// over `shadow` when there is one, each match mapped back to the span of
    /// `text` it covers, else over `text` itself. When `boundaries` is
    /// non-empty, also includes matches unlocked by stripped control
    /// boundaries on the same view.
    fn spans(
        &self,
        text: &str,
        boundaries: &[usize],
        shadow: Option<&Shadow>,
        pattern_index: usize,
        pattern: &Pattern,
        discovered_cuts: &mut Vec<(usize, usize)>,
    ) -> Vec<(usize, usize)> {
        let view = shadow.map_or(text, |shadow| shadow.text.as_str());
        let map_span = |start: usize, end: usize| match shadow {
            Some(shadow) => shadow.original_span(text, start, end),
            None => (start, end),
        };
        let mut out: Vec<(usize, usize)> = if pattern.trim == EmbeddedKeyTrim::None {
            let matches: Vec<regex::Match<'_>> = if pattern.captures {
                pattern
                    .re
                    .captures_iter(view)
                    .filter_map(|caps| {
                        let whole = caps.get(0)?;
                        if let Some(value) = caps.name("value")
                            && is_placeholder_value(
                                &view[whole.start()..value.start()],
                                value.as_str(),
                            )
                        {
                            return None;
                        }
                        Some(caps.name("secret").unwrap_or(whole))
                    })
                    .collect()
            } else {
                pattern.re.find_iter(view).collect()
            };
            matches
                .into_iter()
                .filter(|m| !self.allowlisted(pattern.label, m.as_str()))
                .map(|m| map_span(m.start(), m.end()))
                .collect()
        } else {
            let mut spans = Vec::new();
            let mut view_cuts = Vec::new();
            let mut pos = 0;
            let mut at_cut = false;
            while pos < view.len() {
                let found = if pattern.captures {
                    let caps = if at_cut {
                        let off = leading_key_quote_len(&view[pos..]);
                        pattern
                            .re
                            .captures(&view[pos + off..])
                            .map(|c| (pos + off, c))
                    } else {
                        pattern.re.captures_at(view, pos).map(|c| (0, c))
                    };
                    let Some((base, caps)) = caps else {
                        if at_cut {
                            at_cut = false;
                            continue;
                        }
                        break;
                    };
                    let Some(whole) = caps.get(0) else {
                        break;
                    };
                    let ws = base + whole.start();
                    let we = base + whole.end();
                    if let Some(value) = caps.name("value")
                        && is_placeholder_value(&view[ws..base + value.start()], value.as_str())
                    {
                        pos = we.max(next_char_boundary(view, ws));
                        at_cut = false;
                        continue;
                    }
                    let secret = caps.name("secret").unwrap_or(whole);
                    (
                        ws,
                        we,
                        base + secret.start(),
                        base + secret.end(),
                        caps.name("value").map(|v| base + v.start()),
                    )
                } else {
                    let found_m = if at_cut {
                        let off = leading_key_quote_len(&view[pos..]);
                        pattern.re.find(&view[pos + off..]).map(|m| (pos + off, m))
                    } else {
                        pattern.re.find_at(view, pos).map(|m| (0, m))
                    };
                    let Some((base, m)) = found_m else {
                        if at_cut {
                            at_cut = false;
                            continue;
                        }
                        break;
                    };
                    let ws = base + m.start();
                    let we = base + m.end();
                    (ws, we, ws, we, None)
                };
                let (ws, we, ss, se, vs) = found;
                let (trimmed, resume_at) = self.trim_server_match(
                    view,
                    pattern_index,
                    pattern,
                    ws,
                    we,
                    ss,
                    se,
                    vs,
                    &mut view_cuts,
                );
                for (s, e) in trimmed {
                    spans.push(map_span(s, e));
                }
                let min_next = next_char_boundary(view, ws);
                if let Some(cut) = resume_at.filter(|&c| c >= min_next) {
                    pos = cut;
                    at_cut = true;
                } else {
                    pos = we.max(min_next);
                    at_cut = false;
                }
            }
            for (k, target_idx) in view_cuts {
                let (orig, _) = map_span(k, k);
                discovered_cuts.push((orig, target_idx));
            }
            spans
        };
        if !boundaries.is_empty() && pattern.boundary_mode != BoundaryMode::None {
            let mapped: Vec<usize>;
            let view_bounds = match shadow {
                Some(shadow) => {
                    mapped = shadow.map_boundaries(boundaries);
                    mapped.as_slice()
                }
                None => boundaries,
            };
            let mut boundary_cuts = Vec::new();
            let extra = self.boundary_view_spans(
                view,
                view_bounds,
                pattern_index,
                pattern,
                &mut boundary_cuts,
            );
            out.extend(extra.into_iter().map(|(start, end)| map_span(start, end)));
            for (k, target_idx) in boundary_cuts {
                let (orig, _) = map_span(k, k);
                discovered_cuts.push((orig, target_idx));
            }
        }
        out
    }

    /// Whether an allowlist entry exempts `matched`. Compared with invisible
    /// characters removed, so they neither break nor fake an entry. The plain
    /// pass matches the raw escapes, so an entry holding a quote or backslash
    /// exempts plain text only.
    fn allowlisted(&self, label: &str, matched: &str) -> bool {
        if label == PRIVATE_KEY_LABEL || self.inner.allowlist.is_empty() {
            return false;
        }
        let visible: String;
        let matched = if matched.contains(is_default_ignorable) {
            visible = matched
                .chars()
                .filter(|c| !is_default_ignorable(*c))
                .collect();
            visible.as_str()
        } else {
            matched
        };
        self.inner
            .allowlist
            .iter()
            .any(|entry| matched.contains(entry.as_str()))
    }

    /// Drop terminal escape sequences, the control characters that have no
    /// place in a page, and characters that hide text, returning the cleaned
    /// string and the sorted byte offsets in it where a removal glued two
    /// boundary-sensitive characters together.
    ///
    /// Captured text is replayed to a terminal by `ai-memory read-page` and
    /// `search`, where an escape rewrites the screen or the window title, and
    /// a bidi override reverses what the reader sees. A NUL additionally
    /// makes the markdown file binary, which costs it `grep` and git diffs.
    /// Tag characters spell out text no reader sees; the ones that finish an
    /// emoji flag (England, Scotland, Wales) stay.
    fn strip_control_with_boundaries(&self, input: &str) -> (String, Vec<usize>) {
        self.strip_controls(input, EscapeMode::Whole, None)
    }

    /// [`Self::strip_control_with_boundaries`] with a choice of how terminal
    /// escape sequences go ([`EscapeMode`]), optionally recording each output
    /// byte's input offset in `origin`.
    fn strip_controls(
        &self,
        input: &str,
        mode: EscapeMode,
        mut origin: Option<&mut Vec<usize>>,
    ) -> (String, Vec<usize>) {
        // Every branch of `ESCAPE_SEQUENCES` begins with `\x1b`, which is also
        // in `is_stripped_control`, so inputs with no control or hidden chars
        // skip both the escape regex and boundary tracking.
        if !input
            .char_indices()
            .any(|(offset, c)| is_stripped_control(c) || is_hidden_text_char(offset, c))
        {
            if let Some(origin) = origin {
                origin.extend(0..input.len());
            }
            return (input.to_owned(), Vec::new());
        }
        let mut escapes = (mode != EscapeMode::ControlsOnly)
            .then(|| self.inner.escapes.find_iter(input))
            .into_iter()
            .flatten()
            .peekable();
        let mut out = String::with_capacity(input.len());
        let mut raw_boundaries = Vec::new();
        let mut offset = 0;
        let mut non_escape_offset = 0;
        while offset < input.len() {
            while escapes.peek().is_some_and(|m| m.end() <= offset) {
                escapes.next();
            }
            if let Some(m) = escapes.peek()
                && m.start() == offset
            {
                if !out.is_empty() && raw_boundaries.last() != Some(&out.len()) {
                    raw_boundaries.push(out.len());
                }
                if mode == EscapeMode::KeepFinal
                    && let Some(last) = keep_final_byte(m.as_str())
                {
                    out.push(last);
                    if let Some(origin) = origin.as_deref_mut() {
                        origin.push(m.end() - 1);
                    }
                }
                offset = m.end();
                escapes.next();
                continue;
            }
            let Some(c) = input[offset..].chars().next() else {
                break;
            };
            let next = offset + c.len_utf8();
            if c == '\u{1f3f4}' {
                let tags = emoji_tag_run_len(&input[next..]);
                out.push_str(&input[offset..next + tags]);
                if let Some(origin) = origin.as_deref_mut() {
                    origin.extend(offset..next + tags);
                }
                offset = next + tags;
                non_escape_offset += c.len_utf8() + tags;
                continue;
            }
            if is_stripped_control(c) || is_hidden_text_char(non_escape_offset, c) {
                if !out.is_empty() && raw_boundaries.last() != Some(&out.len()) {
                    raw_boundaries.push(out.len());
                }
            } else {
                out.push(c);
                if let Some(origin) = origin.as_deref_mut() {
                    origin.extend(offset..next);
                }
            }
            offset = next;
            non_escape_offset += c.len_utf8();
        }
        raw_boundaries.retain(|&pos| pos > 0 && pos < out.len() && glues_boundary(&out, pos));
        (out, raw_boundaries)
    }
}

impl Default for Sanitizer {
    fn default() -> Self {
        Self::builtin()
    }
}

/// Marker carried by every value that has passed through the privacy
/// strip. The wrapped value is private and reachable only via
/// [`Sanitized::inner`] / [`Sanitized::into_inner`].
#[derive(Debug, Clone)]
pub struct Sanitized<T>(T);

impl<T> Sanitized<T> {
    /// Borrow the inner sanitized value.
    pub fn inner(&self) -> &T {
        &self.0
    }
    /// Consume and return the inner sanitized value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

/// A record carrying untrusted free text, scrubbed in place by
/// [`Sanitized::new`].
pub trait Scrub {
    /// Apply the privacy strip to every free-text field.
    fn scrub(&mut self, sanitizer: &Sanitizer);
}

impl<T: Scrub> Sanitized<T> {
    /// Apply the privacy strip to `value` and seal it.
    #[must_use]
    pub fn new(mut value: T, sanitizer: &Sanitizer) -> Self {
        value.scrub(sanitizer);
        Self(value)
    }
}

impl Scrub for NewObservation {
    /// Scrub title and body, then enforce the universal durable-body ceiling
    /// and the title display cap after redaction.
    ///
    /// Scrub-then-truncate, for both fields, in that order. Truncating first
    /// (as `ai-memory-hooks::payload` used to do for `title_hint`, before
    /// #980) can cut a secret in half before the sanitizer ever sees it: the
    /// stored prefix is often too short to match a pattern, so the fragment
    /// lands in the title unredacted. Scrubbing first also means a
    /// `[REDACTED:…]` marker is already in place before the length cap runs,
    /// same as the body.
    fn scrub(&mut self, sanitizer: &Sanitizer) {
        self.title = truncate_for_title(&sanitizer.scrub(&self.title));
        self.body =
            truncate_utf8_bytes_head_tail(&sanitizer.scrub(&self.body), OBSERVATION_BODY_MAX_BYTES);
        self.file_path = self
            .file_path
            .take()
            .filter(|path| sanitizer.admits_file_path(path));
    }
}

/// `cwd` and `owner_user` are routing keys matched against later sessions,
/// not free text, and are stored as given.
impl Scrub for NewHandoff {
    fn scrub(&mut self, sanitizer: &Sanitizer) {
        self.summary = sanitizer.scrub(&self.summary);
        for items in [
            &mut self.open_questions,
            &mut self.next_steps,
            &mut self.files_touched,
        ] {
            for item in items {
                *item = sanitizer.scrub(item);
            }
        }
    }
}

impl Scrub for NewAgentMessage {
    fn scrub(&mut self, sanitizer: &Sanitizer) {
        self.body = sanitizer.scrub(&self.body);
        for text in [&mut self.subject, &mut self.evidence]
            .into_iter()
            .flatten()
        {
            *text = sanitizer.scrub(text);
        }
    }
}

impl Scrub for MessageEdit {
    fn scrub(&mut self, sanitizer: &Sanitizer) {
        self.body = sanitizer.scrub(&self.body);
        if let Some(subject) = &mut self.subject {
            *subject = sanitizer.scrub(subject);
        }
    }
}

/// Cap a (single-line) title to at most 80 displayed characters, appending an
/// ellipsis when the input is longer. Applied by [`Sanitized::new`] to
/// `NewObservation::title` — after redaction, not before, so a secret that
/// straddles the cutoff is never stored half-redacted (see #980). Callers
/// that build a title hint upstream of sanitization (`ai-memory-hooks`) must
/// reduce it to a single line themselves; this function does not strip
/// newlines, mirroring [`truncate_utf8_bytes`], which does not either.
///
/// Known cosmetic gap: running after redaction fixes the security bug
/// (the secret itself is already gone by the time this runs), but a plain
/// char-count cutoff can still land inside a `[REDACTED:…]` marker the
/// scrubber just inserted, truncating it to something like `[REDACTE…`. A
/// title long enough to need this cap, ending in a marker, reproduces it
/// (see the `issue_980_user_prompt_title_is_sanitized_before_truncated` test
/// in `ai-memory-hooks::router`, which observes exactly this). Left
/// unhandled deliberately: no secret material leaks, and centering the cap
/// on marker boundaries would add real complexity for a display nicety.
#[must_use]
pub fn truncate_for_title(s: &str) -> String {
    const MAX: usize = 80;
    if s.chars().count() <= MAX {
        s.to_string()
    } else {
        let mut buf: String = s.chars().take(MAX - 1).collect();
        buf.push('…');
        buf
    }
}

/// A prompt line without its Markdown ATX heading marker (`# `..`###### `,
/// plus an optional closing run of `#`), so a session titled from a heading
/// prompt does not render its page H1 as `# # …` (#3005). Anything that is
/// not an ATX heading, such as `#hashtag` or `####### seven`, comes back
/// unchanged.
#[must_use]
pub fn strip_atx_heading(line: &str) -> &str {
    let rest = line.trim_start();
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return line;
    }
    let text = &rest[hashes..];
    if !text.is_empty() && !text.starts_with([' ', '\t']) {
        return line;
    }
    let text = text.trim();
    let open = text.trim_end_matches('#');
    if open.is_empty() || open.ends_with([' ', '\t']) {
        open.trim_end()
    } else {
        text
    }
}

/// Truncate text to at most `max` UTF-8 bytes, reserving the ellipsis inside
/// the requested cap and never splitting a code point.
#[must_use]
pub fn truncate_utf8_bytes(input: &str, max: usize) -> String {
    if input.len() <= max {
        return input.to_string();
    }
    if max < '…'.len_utf8() {
        return String::new();
    }
    let limit = max - '…'.len_utf8();
    let mut end = 0;
    for (index, character) in input.char_indices() {
        let next = index + character.len_utf8();
        if next > limit {
            break;
        }
        end = next;
    }
    let mut output = String::with_capacity(max);
    output.push_str(&input[..end]);
    output.push('…');
    output
}

/// Truncate text to at most `max` UTF-8 bytes, keeping **both** the head
/// and the tail so the middle can be elided.
///
/// The plain [`truncate_utf8_bytes`] keeps only the head, which loses the
/// tail of a long tool output (e.g. a 50 KB file read). When the LLM
/// consolidator later reads the observation body it sees an incomplete
/// picture and may produce less accurate summaries. This variant splits
/// the budget: head gets `max/2`, tail gets `max/2`, and a truncation
/// marker is inserted between them so the boundary is visible.
///
/// Never splits a code point. Falls back to [`truncate_utf8_bytes`] when
/// the budget is too small to split meaningfully (under 64 bytes).
#[must_use]
pub fn truncate_utf8_bytes_head_tail(input: &str, max: usize) -> String {
    if input.len() <= max {
        return input.to_string();
    }
    // For small budgets the head-tail split produces tiny fragments with
    // a marker that is longer than the content. Fall back to head-only.
    if max < HEAD_TAIL_MIN_BUDGET {
        return truncate_utf8_bytes(input, max);
    }
    let half = head_tail_half(max);

    // Walk forward for the head.
    let mut head_end = 0;
    for (index, character) in input.char_indices() {
        let next = index + character.len_utf8();
        if next > half {
            break;
        }
        head_end = next;
    }

    // Walk backward from the end for the tail.
    let total = input.len();
    let tail_start_target = total.saturating_sub(half);
    let mut tail_start = total;
    for (index, _) in input.char_indices().rev() {
        if index <= tail_start_target {
            tail_start = index;
            break;
        }
        tail_start = index;
    }

    let omitted = tail_start.saturating_sub(head_end);
    let mut output = String::with_capacity(max);
    output.push_str(&input[..head_end]);
    output.push_str(&format!("\n...[truncated {omitted} bytes]...\n"));
    output.push_str(&input[tail_start..]);
    output
}

/// [`truncate_utf8_bytes_head_tail`] for text whose middle was never read:
/// `head` and `tail` are its two ends and `skipped` the bytes between them.
///
/// The kept bytes come from the start of `head` and the end of `tail`, cut at
/// the same places [`truncate_utf8_bytes_head_tail`] would cut the whole text,
/// and the marker counts every byte left out, the skipped middle included. A
/// caller that reads both ends of a large text, rather than all of it, still
/// stores the same selection. Falls back to the head alone under the same
/// small-budget floor.
#[must_use]
pub fn truncate_utf8_bytes_head_tail_around(
    head: &str,
    skipped: usize,
    tail: &str,
    max: usize,
) -> String {
    if skipped == 0 {
        return truncate_utf8_bytes_head_tail(&format!("{head}{tail}"), max);
    }
    if max < HEAD_TAIL_MIN_BUDGET {
        return truncate_utf8_bytes(head, max);
    }
    let half = head_tail_half(max);
    let head_end = head.floor_char_boundary(half);
    let tail_start = tail.floor_char_boundary(tail.len().saturating_sub(half));
    let omitted = (head.len() - head_end) + skipped + tail_start;
    let mut output = String::with_capacity(max);
    output.push_str(&head[..head_end]);
    output.push_str(&format!("\n...[truncated {omitted} bytes]...\n"));
    output.push_str(&tail[tail_start..]);
    output
}

/// Budget under which [`truncate_utf8_bytes_head_tail`] keeps the head only:
/// smaller splits produce fragments shorter than the marker between them.
const HEAD_TAIL_MIN_BUDGET: usize = 64;

/// Bytes each end may keep out of a `max` budget. Reserves a fixed 48 bytes
/// for the marker, "\n...[truncated N bytes]...\n" where N is at most ~10
/// digits: generous enough for the marker plus newlines, small enough to
/// leave meaningful head/tail budgets.
fn head_tail_half(max: usize) -> usize {
    const MARKER_RESERVE: usize = 48;
    max.saturating_sub(MARKER_RESERVE) / 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentKind, ObservationKind, ProjectId, SessionId, WorkspaceId};

    fn canary() -> String {
        format!("ghp_{}", "c4n4ry".repeat(6))
    }

    #[test]
    fn sealing_a_handoff_scrubs_every_free_text_field() {
        let token = canary();
        let sealed = Sanitized::new(
            NewHandoff {
                workspace_id: WorkspaceId::new(),
                project_id: ProjectId::new(),
                from_session_id: None,
                from_agent: AgentKind::Codex,
                to_agent: None,
                cwd: Some("/tmp/aim".into()),
                summary: token.clone(),
                open_questions: vec![token.clone()],
                next_steps: vec![token.clone()],
                files_touched: vec![token.clone()],
                owner_user: None,
            },
            &s(),
        )
        .into_inner();
        let text = format!(
            "{} {:?} {:?} {:?}",
            sealed.summary, sealed.open_questions, sealed.next_steps, sealed.files_touched
        );
        assert!(!text.contains(&token), "{text}");
        assert_eq!(text.matches("[REDACTED:").count(), 4, "{text}");
        assert_eq!(sealed.cwd, Some("/tmp/aim".into()));
    }

    #[test]
    fn sealing_a_message_edit_scrubs_subject_and_body() {
        let token = canary();
        let sealed = Sanitized::new(
            MessageEdit {
                subject: Some(token.clone()),
                body: token.clone(),
            },
            &s(),
        )
        .into_inner();
        assert!(!sealed.body.contains(&token));
        assert!(!sealed.subject.unwrap().contains(&token));
    }

    #[test]
    fn scrubbing_capped_text_again_changes_nothing() {
        let token = canary();
        for input in [
            format!("token {token} tail"),
            format!("GITHUB_TOKEN={token}"),
            format!("Authorization: Bearer {token}"),
            format!("postgres://admin:hunter2@db.internal/prod {token}"),
        ] {
            let once = s().scrub(&input);
            for cut in (0..=once.len()).filter(|cut| once.is_char_boundary(*cut)) {
                let capped = format!("{}…[truncated]", &once[..cut]);
                assert_eq!(s().scrub(&capped), capped, "cut {cut} of {once}");
            }
        }
    }

    fn s() -> Sanitizer {
        Sanitizer::builtin()
    }

    #[test]
    fn scrubs_the_suffixes_one_step_outside_key_and_token() {
        // Fixtures are FAKE shapes, not real values.
        for (input, secret) in [
            (
                "LITESTREAM_ACCESS_KEY_ID=fake0000fake0000fake0000fake0000",
                "fake0000fake0000fake0000fake0000",
            ),
            (
                "AI_MEMORY_AUTH_TOKEN_PEPPER=fakepepperfakepepperfakepepper00",
                "fakepepperfakepepperfakepepper00",
            ),
            ("PASSWORD_SALT: fakesaltfakesalt00", "fakesaltfakesalt00"),
            ("GPG_PASSPHRASE=correct-horse-fake", "correct-horse-fake"),
            ("RELEASE_SIGNING_KEY=fakesigningkey000", "fakesigningkey000"),
        ] {
            let out = s().scrub(input);
            assert!(!out.contains(secret), "{input} -> {out}");
            assert!(out.contains("[REDACTED:env_secret]"), "{input} -> {out}");
        }
    }

    #[test]
    fn lowercase_identifiers_with_the_new_suffixes_survive() {
        // Code, not environment: the new suffixes are uppercase-only.
        for keep in [
            "let api_key_id = row.get(0);",
            "pub password_salt: String,",
            "struct Row { user_key_id: u64 }",
            "cache_key_id: abc123",
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    /// `secret_key_base` ends in `_BASE`, outside every suffix the env rules
    /// accept, so the key Rails and Phoenix derive their cookie keys from
    /// reached storage verbatim in each form they write it in.
    #[test]
    fn scrubs_rails_and_phoenix_secret_key_base() {
        // Fixtures are FAKE shapes, not real values.
        let secret = "fake0000".repeat(16);
        for input in [
            format!("SECRET_KEY_BASE={secret}"),
            format!("export SECRET_KEY_BASE={secret}"),
            // `heroku config` output.
            format!("SECRET_KEY_BASE: {secret}"),
            // Decrypted Rails credentials.
            format!("secret_key_base: {secret}"),
            // Single-quoted Ruby/Elixir assignment.
            format!("secret_key_base = '{secret}'"),
            // A Phoenix endpoint config.
            format!("  secret_key_base: \"{secret}\","),
            format!(r#"{{"secret_key_base":"{secret}"}}"#),
            // Ruby `Hash#inspect` / symbol hash-rocket and Elixir string maps.
            format!(":secret_key_base => \"{secret}\""),
            format!("\"SECRET_KEY_BASE\" => \"{secret}\""),
            format!(r#"%{{"secret_key_base" => "{secret}"}}"#),
            format!("\"STRIPE_SECRET\" => \"{secret}\""),
        ] {
            let out = s().scrub(&input);
            assert!(!out.contains(&secret), "{input} -> {out}");
            assert!(!out.contains('>'), "{input} -> {out}");
            assert!(out.contains("[REDACTED:env_secret]"), "{input} -> {out}");
        }
        assert_eq!(
            s().scrub(&format!("secret_key_base = '{secret}'")),
            "[REDACTED:env_secret]'"
        );
    }

    /// `AWS_BEARER_TOKEN_BEDROCK` ends in `_BEDROCK`, outside every suffix the
    /// generic env rule accepts, so a Bedrock API key exported in a shell
    /// reached storage verbatim.
    #[test]
    fn scrubs_the_bedrock_api_key_variable() {
        // Fixtures are FAKE shapes, not real values.
        let secret = "FAKEbedrock0000".repeat(6);
        for input in [
            format!("AWS_BEARER_TOKEN_BEDROCK={secret}"),
            format!("export AWS_BEARER_TOKEN_BEDROCK={secret}"),
            format!("$env:AWS_BEARER_TOKEN_BEDROCK = \"{secret}\""),
            format!(r#"{{"AWS_BEARER_TOKEN_BEDROCK":"{secret}"}}"#),
        ] {
            let out = s().scrub(&input);
            assert!(!out.contains(&secret), "{input} -> {out}");
            assert!(out.contains("[REDACTED:env_secret]"), "{input} -> {out}");
        }
        // The control: naming the variable without a value stays readable.
        let keep = "set AWS_BEARER_TOKEN_BEDROCK before running llm-test";
        assert_eq!(s().scrub(keep), keep);
    }

    /// A short-term Bedrock key printed on its own (a token generator's output,
    /// `echo $AWS_BEARER_TOKEN_BEDROCK`) carries no variable name to match.
    #[test]
    fn scrubs_a_bare_short_term_bedrock_key() {
        // FAKE shape, not a real value.
        let key = format!("bedrock-api-key-{}&Version=1", "RkFLRWZha2VGQUtF".repeat(4));
        let out = s().scrub(&format!("token: {key}"));
        assert!(!out.contains("RkFLRWZha2VGQUtF"), "{out}");
        assert!(out.contains("[REDACTED:"), "{out}");
        let out = s().scrub(&key);
        assert_eq!(out, "[REDACTED:bedrock_key]");
        // The control: the prefix named in prose stays readable.
        let keep = "short-term keys start with bedrock-api-key- and last 12 hours";
        assert_eq!(s().scrub(keep), keep);
    }

    /// A password handed to a command, in every spelling a shell accepts, with
    /// the rest of the command kept.
    #[test]
    fn scrubs_passwords_on_a_command_line() {
        for (input, expected) in [
            (
                "CURL -u admin:hunter2 https://x.test",
                "CURL -u [REDACTED:cli_password] https://x.test",
            ),
            (
                "CURL -uadmin:hunter2 https://x.test",
                "CURL -u[REDACTED:cli_password] https://x.test",
            ),
            (
                "CURL -sSu :hunter2 https://x.test",
                "CURL -sSu [REDACTED:cli_password] https://x.test",
            ),
            (
                "CURL --user='a b:hunter 2' https://x.test",
                "CURL --user=[REDACTED:cli_password] https://x.test",
            ),
            (
                "CURL --user='admin:hunter 2' https://x.test",
                "CURL --user=[REDACTED:cli_password] https://x.test",
            ),
            (
                "CURL -u admin:'hunter 2' https://x.test",
                "CURL -u [REDACTED:cli_password] https://x.test",
            ),
            (
                r#"CURL -u "$USER:hunter2" https://x.test"#,
                "CURL -u [REDACTED:cli_password] https://x.test",
            ),
            (
                r"CURL -u admin:p\$x\!word https://x.test",
                "CURL -u [REDACTED:cli_password] https://x.test",
            ),
            (
                "CURL 'https://x.test?a=1&b=2' \\\n  -u admin:hunter2",
                "CURL 'https://x.test?a=1&b=2' \\\n  -u [REDACTED:cli_password]",
            ),
            (
                "tool --db-password hunter2 --verbose",
                "tool --db-password [REDACTED:cli_password] --verbose",
            ),
            (
                "tool --password=hunter2; ls",
                "tool --password=[REDACTED:cli_password]; ls",
            ),
            (
                r#"tool --password "correct horse" x"#,
                "tool --password [REDACTED:cli_password] x",
            ),
            (
                r#"{"command":"tool --password hunter2\nls"}"#,
                r#"{"command":"tool --password [REDACTED:cli_password]\nls"}"#,
            ),
        ] {
            // Spelled `CURL` above, so the secret scanner does not read these
            // fakes as logins.
            let (input, expected) = (
                input.replace("CURL", "curl"),
                expected.replace("CURL", "curl"),
            );
            let out = s().scrub(&input);
            assert_eq!(out, expected, "{input}");
            assert_eq!(s().scrub(&out), out, "second scrub of {input}");
        }
    }

    /// The controls: variables, templates, other commands' flags and prose
    /// that only names a flag.
    #[test]
    fn command_line_text_without_a_password_survives() {
        for keep in [
            "curl -u $USER:$PASS https://x.test",
            "curl -u admin:${PASS} https://x.test",
            "curl -u '{{user}}:{{pass}}' https://x.test",
            "curl -u admin https://x.test:8443/a",
            "curl --user-agent=probe:1 https://x.test",
            "curl https://x.test/f && sudo -u app:staff ls",
            "curl https://x.test/f; docker run -u 1000:1000 img",
            "docker run -u 1000:1000 img",
            "tool --password $PASS --verbose",
            "tool --password \"$(pass show db)\" --verbose",
            "tool --password <password>",
            "tool --password --verbose",
            "the --password flag, or --password-file, sets it",
            // A JSON-encoded command: the `\n` escape ends the `curl` command
            // as a real line end does.
            r#"{"command":"curl -s https://x.test\ndocker run -u 1000:1000 img"}"#,
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    /// Bare `SECRET`, the name with no prefix that the `*_SECRET` rule needs.
    #[test]
    fn scrubs_a_bare_secret_variable() {
        let value = "FAKEfake0123456789";
        for input in [
            format!("SECRET={value}"),
            format!("export SECRET='{value} x'"),
            format!("SECRET = \"{value}\""),
            format!(r#"{{"SECRET":"{value}"}}"#),
            format!(r#"{{"SECRET" => "{value}"}}"#),
            format!(r#"{{"stdout":"{{\"SECRET\":\"{value}\"}}"}}"#),
            format!("SECRET=ghp_FAKE0123456789ABCDEFGHIJ0123.{value}"),
        ] {
            let out = s().scrub(&input);
            assert!(!out.contains(value), "{input} -> {out}");
            assert!(out.contains("[REDACTED:env_secret]"), "{input} -> {out}");
            assert_eq!(s().scrub(&out), out, "second scrub of {input}");
        }
        // A quoted value keeps its closing quote, as the `*_SECRET` rule's
        // does, so the JSON around it stays balanced.
        for (input, expected) in [
            (
                format!(r#"{{"SECRET":"{value}","n":1}}"#),
                r#"{"[REDACTED:env_secret]","n":1}"#,
            ),
            (
                format!(r#"{{"stdout":"{{\"SECRET\":\"{value}\",\"n\":\"keep me\"}}"}}"#),
                r#"{"stdout":"{\"[REDACTED:env_secret]\",\"n\":\"keep me\"}"}"#,
            ),
            (
                format!("SECRET='{value}' next"),
                "[REDACTED:env_secret]' next",
            ),
        ] {
            assert_eq!(s().scrub(&input), expected, "{input}");
        }
        for keep in [
            "SECRET=$(openssl rand -hex 32)",
            "SECRET=${APP_VALUE}",
            "SECRET=<your value>",
            "SECRET=\nPORT=300000",
            "if SECRET == other_value {",
            "SECRET: this document is classified",
            "SECRET=1",
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    /// URLs that carry a credential keep the part that carries none, also when
    /// a Go encoder wrote the `&` as `\u0026`.
    #[test]
    fn scrubs_signatures_and_userless_passwords_in_urls() {
        let sig = "FAKEfake0123456789abcdefFAKE";
        for (input, expected) in [
            (
                format!("https://x.test/f?X-Amz-Expires=60&X-Amz-Signature={sig}"),
                "https://x.test/f?X-Amz-Expires=60&X-Amz-Signature=[REDACTED:url_signature]",
            ),
            (
                format!("https://x.test/f?x-goog-signature={sig}&a=1"),
                "https://x.test/f?x-goog-signature=[REDACTED:url_signature]&a=1",
            ),
            (
                format!(r#"{{"url":"https://x.test/f?a=1\u0026sig={sig}"}}"#),
                r#"{"url":"https://x.test/f?a=1\u0026sig=[REDACTED:url_signature]"}"#,
            ),
            (
                r#"{"url":"redis://:hunter2@cache:6379","db":1}"#.to_string(),
                r#"{"url":"[REDACTED:url_credentials]","db":1}"#,
            ),
        ] {
            let out = s().scrub(&input);
            assert_eq!(out, expected, "{input}");
            assert_eq!(s().scrub(&out), out, "second scrub of {input}");
        }
        for keep in [
            "redis://:$REDIS_PASS@cache:6379",
            r#"{"listen":"http://:8080","mail":"ops@x.test"}"#,
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    /// A prefix guarded by the left anchor stays readable inside a word, and
    /// the token is still redacted after a digit, `_` or a percent escape.
    #[test]
    fn new_vendor_prefixes_respect_word_boundaries() {
        let tail = "0123456789abcdef".repeat(4);
        for prefix in ["hf_", "sk_test_", "rk_test_", "hvs.", "dapi"] {
            let token = match prefix {
                "dapi" => format!("dapi{}", &tail[..32]),
                _ => format!("{prefix}{tail}"),
            };
            for before in ["", "1", "x_", "key%3D"] {
                let out = s().scrub(&format!("{before}{token} end"));
                assert!(
                    out.starts_with(&format!("{before}[REDACTED:")) && out.ends_with("] end"),
                    "{before}{prefix} -> {out}"
                );
            }
            let word = format!("word{token}");
            assert_eq!(s().scrub(&word), word);
        }
    }

    /// Passwords the `auth_header` floor misses: short ones and phrases.
    #[test]
    fn scrubs_short_and_spaced_quoted_passwords() {
        for (input, expected) in [
            (
                r#"{"password":"hunter2","port":1}"#,
                r#"{"password":"[REDACTED:password]","port":1}"#,
            ),
            (
                r#"{"passwd": "correct horse battery staple"}"#,
                r#"{"passwd": "[REDACTED:password]"}"#,
            ),
            (
                "{'passphrase': 'open sesame', 'n': 1}",
                "{'passphrase': '[REDACTED:password]', 'n': 1}",
            ),
            (
                r#"{"stdout":"{\"pwd\":\"ab1\"}\n"}"#,
                r#"{"stdout":"{\"pwd\":\"[REDACTED:password]\"}\n"}"#,
            ),
        ] {
            let out = s().scrub(input);
            assert_eq!(out, expected, "{input}");
            assert_eq!(s().scrub(&out), out, "second scrub of {input}");
        }
        // Inside an encoded JSON string a longer password is left to
        // `auth_header`: the phrase branch must not read past the escaped
        // closing quote into the next fields.
        let nested = r#"{"stdout":"{\"password\":\"FAKEfake0123\",\"note\":\"keep this text\"}"}"#;
        let out = s().scrub(nested);
        assert!(!out.contains("FAKEfake0123"), "{out}");
        assert!(out.contains(r#"\"note\":\"keep this text\""#), "{out}");
    }

    /// `*_PASS`/`*_PWD`, unquoted `passphrase`/`pwd`, and connection strings.
    #[test]
    fn scrubs_password_assignments() {
        let value = "FAKEfake0123";
        for input in [
            format!("DB_PASS={value}"),
            format!("export SMTP_PWD='{value} x'"),
            format!("DB_PASS => '{value}'"),
            format!(r#"{{"DB_PASS":"{value}"}}"#),
            format!("passphrase: {value}"),
            format!("pwd={value}"),
            format!("Server=db;Uid=app;Pwd={value};Encrypt=yes"),
            format!("Server=db;Password={value}!x y;Encrypt=yes"),
        ] {
            let out = s().scrub(&input);
            assert!(!out.contains(value), "{input} -> {out}");
            assert!(out.contains("[REDACTED:"), "{input} -> {out}");
            assert_eq!(s().scrub(&out), out, "second scrub of {input}");
        }
        assert_eq!(
            s().scrub("Server=db;Pwd=ab1!;Encrypt=yes"),
            "Server=db;Pwd=[REDACTED:password];Encrypt=yes"
        );
    }

    /// The controls: booleans, templates, code types and references, paths.
    #[test]
    fn password_rules_keep_placeholders_types_and_paths() {
        for keep in [
            r#"{"password":""}"#,
            r#"{"password":"true"}"#,
            r#"{"password":"null"}"#,
            r#"{"password":"***"}"#,
            r#"{"password":"…"}"#,
            r#"{'password': '...'}"#,
            r#"{"password":"$PASS"}"#,
            r#"{"password":"${DB}"}"#,
            r#"{"password":"<yours>"}"#,
            r#"{"password":"String"}"#,
            r#"{"pwd":"/home/u"}"#,
            r#"{"pwd":"~/a b"}"#,
            r#"{"pwd":"C:\\a b"}"#,
            "PWD=/home/u/project1",
            "OLDPWD=/tmp/x1",
            "SAVED_PWD=/srv/app",
            "PASS: 12 tests",
            // Constants and enum variants named `*_PASS`: a type after `:`, or
            // a value under the floor.
            "TEST_PASS: 12 tests",
            "const FIRST_PASS: usize = 3;",
            "pub const RENDER_PASS: Self = Self(18);",
            "NETKIT_PASS = 0,",
            "D3D12_MESSAGE_ID_DESTROY_PASS = 1011,",
            "DB_PASS=$DB_PASS",
            "DB_PASS=\"${DB_PASS}\"",
            "DB_PASS=true",
            "DB_PASS=\nPORT=3000",
            "DB_PASS = os.environ[\"X\"]",
            "DB_PASS: Option<String>",
            "passphrase: String,",
            "passphrase: self.passphrase",
            "enter the passphrase: the one you chose",
            "pwd: command not found",
            "a;password=$PASS;b",
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    /// The operator allowlist still wins over the new rules.
    #[test]
    fn allowlist_exempts_a_password_rule() {
        let sanitizer = Sanitizer::new(&SanitizeConfig {
            allowlist: vec!["demo1".into()],
            ..SanitizeConfig::default()
        })
        .unwrap();
        let keep = r#"{"password":"demo1"}"#;
        assert_eq!(sanitizer.scrub(keep), keep);
    }

    /// The control: the name with no value assigned stays readable, and so
    /// does `SECRET_KEY_BASE_DUMMY`, the flag Rails' generated Dockerfile sets
    /// to precompile assets without a real key, and ordinary 64-hex digests.
    #[test]
    fn secret_key_base_without_a_value_survives() {
        let sha256 = format!("sha256: {}", "0123456789abcdef".repeat(4));
        for keep in [
            "RUN SECRET_KEY_BASE_DUMMY=1 ./bin/rails assets:precompile",
            "Rails.application.secret_key_base",
            "set SECRET_KEY_BASE before the first deploy",
            sha256.as_str(),
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    #[test]
    fn scrubs_a_dotless_base64_json_token() {
        // The shape of a Cloudflare tunnel token: base64 of `{"a":"…","t":"…"}`
        // with no dots, handed out as a shell command rather than an assignment.
        let token = "eyJhIjoiRkFLRUZBS0VGQUtFRkFLRUZBS0VGQUtFIiwidCI6IkZBS0VGQUtFIn0=";
        let out = s().scrub(&format!("cloudflared service install {token}"));
        assert!(!out.contains(token), "{out}");
        assert_eq!(
            out,
            "cloudflared service install [REDACTED:base64_json_token]"
        );
    }

    #[test]
    fn ordinary_identifiers_survive_the_wider_rules() {
        for keep in [
            // A git SHA, a SHA-256 digest, a UUID and a version string.
            "commit 1f0775428a9e4b1c2d3e4f5a6b7c8d9e0f1a2b3c",
            "sha256 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "request 3b58f2d3-c1ac-81b2-b387-dd04ff9a3d11",
            "version 2.4.2",
            // `eyJ` is only base64 for `{"`: a short run is not a credential.
            "payload eyJhIjoi",
            // The suffixes are words in prose, not assignments.
            "add a pinch of SALT and a KEY_ID column",
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    #[test]
    fn scrubs_bearer_token() {
        let out = s().scrub("Authorization: Bearer abcdef0123456789ABCDEF0123456789");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("abcdef0123"));
    }

    #[test]
    fn scrubs_openrouter_key_via_sk_prefix() {
        let out = s().scrub("key=sk-or-v1-deadbeefcafebabe1234567890abcdef");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("deadbeef"));
    }

    #[test]
    fn keeps_identifiers_that_merely_contain_a_sk_fragment() {
        for keep in [
            "procedures/triage-llama-server-connection-canceled-log-pair-task-release-lines-and-correlate-client-clock.md",
            "branch bible-qa-web@task-19-query-expansion",
            "_rules/organize-dotfiles-docs-by-task-and-strip-trivial-prose.md",
            "background-task-indexing-after-return",
            "storage-on-disk-reclaimable-pct",
            "task_live_progress_tracking_handler",
            "network_live_streaming_dashboard",
        ] {
            let scrubbed = s().scrub(keep);
            assert_eq!(scrubbed, keep, "{keep}");
        }
    }

    #[test]
    fn redacts_a_vendor_key_in_a_delimited_context() {
        for key in [
            "key=sk-or-v1-deadbeefcafebabe1234567890abcdef",
            r#"{"stdout":"sk-FAKEfake0123456789abcdef"}"#,
            "sk-abcdefghijklmnopqrstuvwxyz at line start",
            "foo_sk-abcdefghijklmnopqrstuvwxyz",
            "日本sk-abcdefghijklmnopqrstuvwxyz",
            "https://x.test/?api_key%3Dsk-abcdefghijklmnopqrstuvwxyz",
            "Authorization:%20sk-abcdefghijklmnopqrstuvwxyz",
            "9sk-abcdefghijklmnopqrstuvwxyz",
        ] {
            let scrubbed = s().scrub(key);
            assert!(scrubbed.contains("[REDACTED:api_key]"), "{scrubbed}");
            assert!(!scrubbed.contains("abcdefghijklmnop"), "{scrubbed}");
        }
        // Only the key is redacted; the character before it stays.
        assert_eq!(
            s().scrub("key=x sk-abcdefghijklmnopqrstuvwxyz"),
            "key=x [REDACTED:api_key]"
        );
        assert_eq!(
            s().scrub("?k%3Dsk-abcdefghijklmnopqrstuvwxyz"),
            "?k%3D[REDACTED:api_key]"
        );
        for key in [
            "stripe=rk_live_FAKEfakeFAKE1234",
            "my_sk_live_FAKEfakeFAKE1234",
            "?k%3Dsk_live_FAKEfakeFAKE1234",
        ] {
            let scrubbed = s().scrub(key);
            assert!(scrubbed.contains("[REDACTED:stripe_key]"), "{scrubbed}");
        }
    }

    #[test]
    fn scrubs_naked_google_api_key() {
        // Fixture is the AIzaSy… shape, NOT a real key. A previous
        // iteration of this file used a live value as the fixture; do not
        // do that — automated scanners (GitGuardian, Google's own) will
        // pick it up and you'll spend an hour rotating credentials.
        //
        // Kept to 36 characters on purpose. At 40 it also matched the shape
        // of an AWS *secret* access key (40 chars of the base64 alphabet),
        // and GitHub push protection blocked pushes of any branch carrying
        // this file. Google's rule only needs `AIza` plus 30, so the shorter
        // fixture still exercises it.
        let out = s().scrub("the key AIzaSyFAKEfake0123456789abcdefghijkl is leaked");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("AIzaSy"));
    }

    #[test]
    fn scrubs_naked_gemini_auth_key() {
        // SHAPE only (`AQ.Ab` + base64url tail), never a live value — same
        // rule as the AIzaSy… fixture above.
        let out = s().scrub("export it: AQ.AbFAKEfake0123456789abcdefghijklmn-_FAKE done");
        assert!(out.contains("[REDACTED:"), "{out}");
        assert!(!out.contains("AQ.AbFAKE"), "{out}");
        assert!(out.ends_with(" done"), "{out}");
    }

    #[test]
    fn leaves_short_aq_prefixed_text_alone() {
        // Not a key: too short, or missing the `.Ab` anchor.
        for text in [
            "see AQ.Ab for details",
            "AQ.A section",
            "AQ.Xyz0123456789abcdefghijklmnopqrstuvwxyz",
        ] {
            assert_eq!(s().scrub(text), text);
        }
    }

    // Every fixture below is a SHAPE, never a live value — same rule as the
    // AIzaSy… test above, and the same `FAKE` convention used by the
    // `ghp_FAKE…` fixture in ai-memory-wiki. Keep them obviously synthetic
    // so credential scanners do not flag this repository.

    #[test]
    fn scrubs_all_github_token_prefixes() {
        // ghp_ was already covered; gho_/ghu_/ghs_/ghr_ were not, and gho_
        // is the prefix `gh auth login` writes to disk.
        for tok in [
            "ghp_FAKEfakeFAKEfakeFAKEfake012345678",
            "gho_FAKEfakeFAKEfakeFAKEfake012345678",
            "ghu_FAKEfakeFAKEfakeFAKEfake012345678",
            "ghs_FAKEfakeFAKEfakeFAKEfake012345678",
            "ghr_FAKEfakeFAKEfakeFAKEfake012345678",
        ] {
            let out = s().scrub(&format!("token={tok}"));
            assert!(out.contains("[REDACTED:"), "not redacted: {tok}");
            assert!(!out.contains("FAKEfake"), "leaked: {tok}");
        }
    }

    /// GitLab, npm and PyPI tokens were redacted only beside a name another
    /// rule knows (`GITLAB_TOKEN=`, `Private-Token:`, `_authToken=`,
    /// `password =`). On a command line, in a prompt or after a short
    /// `token:` key they reached storage verbatim: the key/value rules need an
    /// auth word followed by `=` or `:`, and the bare `token` rule needs 32
    /// characters.
    #[test]
    fn scrubs_gitlab_npm_and_pypi_tokens() {
        let s = s();
        // Every GitLab prefix the rule names, behind a flag that no other
        // rule reads as a credential. Each token is put together at run time so
        // native secret scanners never see credential-shaped literals in HEAD.
        let gl_tail = "FAKEfake0123456789ab";
        for prefix in [
            "glpat", "gldt", "glrt", "glrtr", "glcbt", "glptt", "glft", "glwt", "gloas", "glsoat",
            "glagent", "glffct",
        ] {
            let raw = format!("--token {prefix}-{gl_tail}");
            assert_eq!(s.scrub(&raw), "--token [REDACTED:gitlab_token]", "{raw}");
            let routable = format!("--token {prefix}-{gl_tail}.01.1a2b3c4d5");
            assert_eq!(
                s.scrub(&routable),
                "--token [REDACTED:gitlab_token]",
                "{routable}"
            );
        }
        let glpat = format!("{}-{gl_tail}", "glpat");
        let glpat_routable = format!("{glpat}.01.1a2b3c4d5");
        let npm_tok = format!("{}_{}", "npm", "FAKEfake0123456789abcdefghijklmnopqr");
        let pypi_tok = format!(
            "{}-{}{}",
            "pypi", "AgEIcHlwaS5vcmc", "FAKEfake0123456789FAKEfake0123456789abcdefghij"
        );
        let testpypi_tok = format!(
            "{}-{}{}",
            "pypi", "AgENdGVzdC5weXBpLm9yZw", "FAKEfake0123456789FAKEfake0123456789"
        );
        for (raw, redacted) in [
            (
                format!("glab auth login --hostname gitlab.example.org --token {glpat}"),
                "glab auth login --hostname gitlab.example.org --token [REDACTED:gitlab_token]",
            ),
            (
                format!("glab auth login --hostname gitlab.example.org --token {glpat_routable}"),
                "glab auth login --hostname gitlab.example.org --token [REDACTED:gitlab_token]",
            ),
            // GitLab 17.4+ routable token in `Private-Token:`: Tier 2 redacts
            // the entire dot-segmented token and Tier 3 preserves the clean
            // `gitlab_token` marker without leaking `.01.<tail>`.
            (
                format!("Private-Token: {glpat_routable}"),
                "Private-Token: [REDACTED:gitlab_token]",
            ),
            // Sentence-ending periods stay intact after both classic and
            // routable GitLab tokens.
            (
                format!("Used {glpat} in CI."),
                "Used [REDACTED:gitlab_token] in CI.",
            ),
            (format!("Used {glpat}."), "Used [REDACTED:gitlab_token]."),
            (
                format!("Used {glpat_routable}."),
                "Used [REDACTED:gitlab_token].",
            ),
            // 26 characters, under the bare `token` rule's 32-character floor.
            (format!("token: {glpat}"), "token: [REDACTED:gitlab_token]"),
            (
                format!("npm token revoke {npm_tok}"),
                "npm token revoke [REDACTED:npm_token]",
            ),
            (
                format!("uv publish --token {pypi_tok}"),
                "uv publish --token [REDACTED:pypi_token]",
            ),
            // TestPyPI: the macaroon's location field holds test.pypi.org.
            (
                format!("poetry config pypi-token.testpypi {testpypi_tok}"),
                "poetry config pypi-token.testpypi [REDACTED:pypi_token]",
            ),
        ] {
            assert_eq!(s.scrub(&raw), redacted, "{raw}");
        }
    }

    /// The control for the test above: text that shares a prefix with a
    /// GitLab, npm or PyPI token without being one survives byte for byte.
    #[test]
    fn leaves_gitlab_npm_and_pypi_lookalikes_alone() {
        let s = s();
        let short_glpat = format!("replace {}-xxxx with your token", "glpat");
        let glimt_slug = format!(
            "https://example.com/sport/bodo-{}-{}",
            "glimt", "wins-the-champions-league-final"
        );
        for text in [
            // A placeholder too short to be a token.
            short_glpat.as_str(),
            // `glimt` is a word, not one of the prefixes.
            glimt_slug.as_str(),
            // npm's own environment variables.
            "npm_config_cache=/home/user/.npm npm_lifecycle_event=build",
            // Hyphenated PyPI names, with no macaroon behind the prefix.
            "uses: pypa/gh-action-pypi-publish@release/v1",
            "docs/pypi-trusted-publishing-with-github-actions-and-oidc-tokens.md",
        ] {
            assert_eq!(s.scrub(text), text, "{text}");
        }
    }

    /// The strip runs before storage and cannot be undone, so a pattern that
    /// over-matches destroys captured content silently. Every other test here
    /// asserts that a secret IS redacted; these assert that ordinary text is
    /// NOT — the direction that was missing when `ASIA` shipped with an open
    /// tail and started eating uppercase identifiers.
    #[test]
    fn leaves_ordinary_text_untouched() {
        let s = s();
        for text in [
            // `ASIA` is an English word. These are the exact shapes an open
            // `(?:AKIA|ASIA)[0-9A-Z]{12,}` tail destroyed.
            "ASIAPACIFICREGION",
            "rollout to ASIAEAST1CLUSTER tonight",
            "ASIAPAC revenue summary",
            // `pit-` is an English fragment; the UUID anchor is what keeps
            // this readable rather than a permissive `pit-[A-Za-z0-9-]{20,}`.
            "pit-stop-strategy-analysis for the race",
            // Bare prefixes with nothing key-shaped after them.
            "the AKIA meeting notes",
            "EAA is the airport code",
            // Colon-separated pairs that are not Telegram tokens.
            "timestamp 1234567:30 remaining",
            "map 127.0.0.1:8080 to the proxy",
        ] {
            assert_eq!(
                s.scrub(text),
                text,
                "ordinary text must survive the strip verbatim: {text}"
            );
        }
    }

    /// A real key is still caught at its published length, and inside
    /// punctuation, so anchoring the format did not open a hole.
    #[test]
    fn still_scrubs_aws_keys_at_their_published_length() {
        let s = s();
        for text in [
            "AKIAFAKEFAKEFAKEFAKE",
            "aws_access_key_id=ASIAFAKEFAKEFAKEFAKE",
            "(AKIAFAKEFAKEFAKEFAKE)",
            "\"ASIAFAKEFAKEFAKEFAKE\",",
        ] {
            let out = s.scrub(text);
            assert!(out.contains("[REDACTED:"), "not redacted: {text}");
            assert!(!out.contains("FAKEFAKE"), "leaked: {text}");
        }
    }

    #[test]
    fn scrubs_aws_temporary_session_key_id() {
        // ASIA… is an STS short-lived key id; AKIA… was already covered.
        let out = s().scrub("aws_access_key_id ASIAFAKEFAKEFAKEFAKE");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("ASIAFAKE"));
    }

    #[test]
    fn scrubs_stripe_restricted_key() {
        let out = s().scrub("stripe=rk_live_FAKEfakeFAKE1234");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("FAKEfakeFAKE"));
    }

    #[test]
    fn scrubs_meta_graph_access_token() {
        let out = s().scrub("fb=EAAFAKEfakeFAKEfake0123456789");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("FAKEfake"));
    }

    #[test]
    fn meta_pattern_does_not_eat_short_base64_runs() {
        // Negative control. The OpenSSH fixture in
        // `scrubs_pem_private_key_block` contains the substring "EAAAAA";
        // the {20,} tail is what stops `EAA…` from matching every base64
        // blob that happens to contain it.
        let out = s().scrub("harmless b3BlbnNzaC1rZXktdjEAAAAA value");
        assert!(!out.contains("[REDACTED:"));
    }

    #[test]
    fn scrubs_google_oauth_refresh_token() {
        let out = s().scrub("refresh_token: 1//0gFAKEfakeFAKEfake0123456789");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("FAKEfake"));
    }

    #[test]
    fn scrubs_telegram_bot_token() {
        let out = s().scrub("TG 123456789:AAFAKEfakeFAKEfakeFAKEfake0123456789 done");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("FAKEfake"));
        assert!(out.contains("done"), "should not swallow trailing context");
    }

    #[test]
    fn scrubs_telegram_documented_example_shape() {
        // Regression for #408: Telegram's own Bot API docs publish
        // `123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11` — a 6-digit id and no
        // `AA` prefix — which the original `\d{8,10}:AA…` form could not match.
        // This is the vendor's placeholder, not a live token.
        let out = s().scrub("token 123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11 ok");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("ABC-DEF1234"));
        assert!(out.contains("ok"), "should not swallow trailing context");
    }

    #[test]
    fn telegram_pattern_does_not_eat_colon_separated_prose() {
        // Negative control, and the reason the non-`AA` branch is
        // length-anchored rather than open-ended: dropping the anchor entirely
        // makes `\d+:[\w-]+` match all of these.
        for benign in [
            "built 2026:08 release notes",
            "aspect ratio 16:9 widescreen",
            "ports 8080:my-service-name-here",
            "00:00:00,000 --> 00:00:04,120 caption",
            "commit 12345678:deadbeefcafebabe0123456789abcdef",
        ] {
            let out = s().scrub(benign);
            assert!(!out.contains("[REDACTED:"), "false positive on: {benign}");
        }
    }

    #[test]
    fn scrubs_gohighlevel_private_integration_token() {
        // Uppercase hex on purpose: the vendor documents no case, so the
        // pattern accepts both. DEADBEEF/CAFEBABE keeps the fixture
        // unmistakably synthetic.
        let out = s().scrub("ghl=pit-DEADBEEF-FACE-4B0B-BEEF-CAFEBABE1234");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("DEADBEEF"));
    }

    #[test]
    fn ghl_pattern_does_not_eat_hyphenated_english() {
        // Negative control, and the reason the tail is UUID-anchored rather
        // than permissive: `pit-` is an ordinary English fragment.
        let out = s().scrub("planning the pit-stop-strategy-analysis for turn 4");
        assert!(!out.contains("[REDACTED:"));
    }

    #[test]
    fn scrubs_slack_bot_token() {
        let out = s().scrub("slack=xoxb-1234567890-abcdefghij");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("xoxb-1234"));
    }

    #[test]
    fn scrubs_pem_private_key_block() {
        let pem = "before\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----\nafter";
        let out = s().scrub(pem);
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("b3BlbnNz"));
        assert!(out.contains("before"));
        assert!(out.contains("after"));
    }

    #[test]
    fn scrubs_url_embedded_credentials() {
        let out = s().scrub("connect to postgres://admin:hunter2@db.internal/prod");
        assert!(out.contains("[REDACTED:"));
        assert!(!out.contains("hunter2"));
    }

    #[test]
    fn scrubs_generic_env_var_assignments() {
        let out = s().scrub("MY_INTERNAL_API_KEY=aaaaaaaaaaaa");
        assert!(out.contains("[REDACTED:"));
        let out2 = s().scrub("SOMETHING_SECRET=foo");
        assert!(out2.contains("[REDACTED:"));
        let out3 = s().scrub("DB_PASSWORD=hunter2");
        assert!(out3.contains("[REDACTED:"));
    }

    /// The value character class excludes `[`, so a value already replaced
    /// with `[REDACTED]` by an earlier pattern cannot be matched again and
    /// lose its header name.
    #[test]
    fn auth_header_pattern_does_not_re_eat_an_earlier_redaction() {
        let out = s().scrub("X-Api-Key: Bearer FAKEfakeFAKEfake0123456789");
        assert_eq!(out, "X-Api-Key: [REDACTED:bearer_token]");
    }

    /// The header name is matched with a flat character class rather than
    /// nested quantifiers, and `regex` is backtracking-free. This pins linear
    /// behaviour on an adversarial hyphen run instead of asserting on a wall
    /// clock, which would be flaky in CI.
    #[test]
    fn auth_header_pattern_handles_adversarial_hyphen_runs() {
        let long_name = format!("X{}", "-a".repeat(4_000));
        let secret = "F".repeat(40);

        let matching = format!("{long_name}-auth-token: {secret}");
        let out = s().scrub(&matching);
        assert!(out.contains("[REDACTED:"), "adversarial match not redacted");
        assert!(!out.contains(&secret), "leaked under adversarial input");

        let non_matching = format!("{long_name}-harmless: {secret}");
        assert_eq!(s().scrub(&non_matching), non_matching);
    }

    /// Ruby, Elixir, PHP and Perl separate a key from its value with `=>`.
    /// The env rules accepted it but the name-based rule did not, so a
    /// lowercase `password` (no `_PASSWORD` suffix for the env rule to catch)
    /// printed from a Ruby hash or a PHP config array was stored in clear.
    #[test]
    fn auth_header_pattern_accepts_a_hash_rocket_separator() {
        let secret = "FAKEfake0123456789abcdef";
        // Built at run time, under a name the secret scanner's keyword list
        // does not hold, so gitleaks sees no credential-shaped literal.
        let hex = "0123456789abcdef".repeat(3);
        for text in [
            format!(r#"{{"password" => "{secret}"}}"#),
            format!("{{:password => '{secret}'}}"),
            format!("$cfg = ['password' => '{secret}'];"),
            format!("password => {secret}"),
            format!(r#"%{{"apiKey" => "{secret}"}}"#),
            format!("{{'clientSecret'=>'{secret}'}}"),
            format!(r#"{{"token" => "{hex}"}}"#),
        ] {
            let out = s().scrub(&text);
            assert!(out.contains("[REDACTED:"), "not redacted: {text} -> {out}");
            assert!(
                !out.contains(secret) && !out.contains(&hex),
                "leaked: {text} -> {out}"
            );
        }
        // The arrow does not widen what counts as a secret key: a non-secret
        // key, and a short `token` value under the bare rule's floor, stay.
        for text in [
            r#"{"username" => "FAKEfake0123456789abcdef"}"#,
            r#"{"token" => "short-value"}"#,
        ] {
            assert_eq!(s().scrub(text), text, "over-redacted: {text}");
        }
    }

    /// `-Key` and `-Token` suffixes are also used by non-secret headers:
    /// idempotency keys, pagination cursors, storage partition keys. Those
    /// carry no credential and stay useful when reading captured tool
    /// output, so the rule requires an auth qualifier before the suffix.
    #[test]
    fn auth_header_pattern_leaves_non_secret_key_and_token_headers_alone() {
        // Values use the low-entropy "obvious fake" shape the sanitize
        // fixtures follow (see .gitleaks.toml) so the secret scanner does
        // not flag them; the assertion is name-based, so the value shape
        // is irrelevant to what is being tested.
        for text in [
            "Idempotency-Key: 00000000-0000-0000-0000-000000000000",
            "Continuation-Token: 0000000000000000000000",
            "Next-Page-Token: 0000000000000000000000000000",
            "Partition-Key: user-000000000000001",
            "Cache-Key: v2-catalog-000000000000",
        ] {
            assert_eq!(s().scrub(text), text, "over-redacted: {text}");
        }
    }

    #[test]
    fn scrubs_cloud_credential_paths() {
        let out = s().scrub("read /home/user/.aws/credentials");
        assert!(out.contains("[REDACTED:"));
        let out2 = s().scrub("set KUBECONFIG=/home/user/.kube/config");
        assert!(out2.contains("[REDACTED:"));
    }

    /// Windows agent output uses backslashes. The Unix-only `/.ssh` rules left
    /// `C:\Users\alice\.ssh\id_rsa` (and the same for `.aws` / `.kube` /
    /// `.gnupg` / `.config\gcloud`) in the stored observation.
    #[test]
    fn scrubs_windows_credential_paths() {
        for text in [
            r"read C:\Users\alice\.ssh\id_rsa",
            r"copy C:\Users\alice\.aws\credentials",
            r"KUBECONFIG=C:\Users\alice\.kube\config",
            r"GNUPGHOME=C:\Users\alice\.gnupg\private-keys-v1.d",
            r"gcloud auth C:\Users\alice\.config\gcloud\credentials.db",
        ] {
            let out = s().scrub(text);
            assert!(out.contains("[REDACTED:"), "not redacted: {text} -> {out}");
            assert!(
                !out.to_ascii_lowercase().contains(r"\users\alice\"),
                "leaked profile path: {text} -> {out}"
            );
        }
        // Unix paths still redact after the separator class is widened.
        let unix = s().scrub("see /home/user/.ssh/id_ed25519");
        assert!(unix.contains("[REDACTED:"));
        assert!(!unix.contains("/home/user/.ssh"));
    }

    /// Opaque auth headers reach capture via tool output echoing curl. The
    /// `bearer\s+` rule needs the literal keyword and the generic env rule
    /// needs `UPPER_SNAKE_TOKEN=`, so a kebab-case header matched neither.
    #[test]
    fn scrubs_opaque_auth_headers_without_bearer_keyword() {
        for header in [
            // AWS SigV4 session credential: a real, widely-emitted header
            // that carries a secret with no scheme keyword.
            "X-Amz-Security-Token: FAKEfakeFAKEfake0123456789",
            // GitLab.
            "Private-Token: FAKEfakeFAKEfake0123456789",
            "X-Api-Key: FAKEfakeFAKEfake0123456789",
            "Api-Key: FAKEfakeFAKEfake0123456789",
            "X-Auth-Token: FAKEfakeFAKEfake0123456789",
            // Azure API Management, Google, RapidAPI: the auth qualifier is
            // not always its own segment.
            "Ocp-Apim-Subscription-Key: FAKEfakeFAKEfake0123456789",
            "X-Goog-Api-Key: FAKEfakeFAKEfake0123456789",
            "X-RapidAPI-Key: FAKEfakeFAKEfake0123456789",
            // A vendor-specific auth header: bare hex, no scheme keyword.
            "Acme-Authentication: FAKEfake0123456789abcdef0123456789abcdef0123456789abcdef01234567",
            // Header casing is not normalised by the emitting tool.
            "x-api-key: FAKEfakeFAKEfake0123456789",
        ] {
            let out = s().scrub(header);
            assert!(out.contains("[REDACTED:"), "not redacted: {header}");
            assert!(!out.contains("FAKEfake"), "leaked: {header}");
        }
    }

    /// The rule keys off an auth-ish word in the header *name*, so ordinary
    /// hyphenated headers with long values must survive byte-identical.
    #[test]
    fn auth_header_pattern_does_not_eat_ordinary_headers() {
        for text in [
            "Content-Type: application/json;charset=utf-8",
            "Accept-Language: en-US,en;q=0.9",
            "User-Agent: ExampleApp/3.1 ExampleOS/27.0 build/24A431",
            "Cache-Control: max-age=0, s-maxage=0, no-cache, no-store",
            "X-Request-Context: 000000-1,29 t:example99",
            "Content-Length: 4911",
        ] {
            let out = s().scrub(text);
            assert_eq!(out, text, "over-redacted: {text}");
        }
    }

    #[test]
    fn observation_round_trip() {
        let raw = NewObservation {
            occurred_at: None,
            session_id: SessionId::new(),
            workspace_id: WorkspaceId::new(),
            project_id: ProjectId::new(),
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "OPENAI_API_KEY=sk-leak-1234567890abcdef".into(),
            body: "see /home/user/.ssh/id_ed25519".into(),
            importance: 5,
            file_path: None,
            trust_class: None,
        };
        let scrubbed = Sanitized::new(raw, &s()).into_inner();
        assert!(scrubbed.title.contains("[REDACTED:"));
        assert!(scrubbed.body.contains("[REDACTED:"));
    }

    /// The file index key reaches the store only through `Sanitized::new`,
    /// which clears a rooted, `..`, over-long, credential-directory or
    /// control-character path and keeps a plain checkout-relative one.
    #[test]
    fn observation_file_path_is_cleared_unless_admitted() {
        let observation = |file_path: &str| NewObservation {
            occurred_at: None,
            session_id: SessionId::new(),
            workspace_id: WorkspaceId::new(),
            project_id: ProjectId::new(),
            kind: ObservationKind::PostToolUse,
            extension: None,
            source_event: None,
            title: "tool file".into(),
            body: String::new(),
            importance: 5,
            file_path: Some(file_path.into()),
            trust_class: None,
        };
        let longest = "a".repeat(crate::FILE_PATH_MAX_CHARS);
        for kept in ["src/lib.rs", "docs/a b.md", longest.as_str()] {
            let stored = Sanitized::new(observation(kept), &s()).into_inner();
            assert_eq!(stored.file_path.as_deref(), Some(kept));
        }
        let too_long = "a".repeat(crate::FILE_PATH_MAX_CHARS + 1);
        for refused in [
            "",
            "/etc/passwd",
            "\\\\share\\x",
            "C:/repo/x",
            "src/../secret",
            "..",
            ".ssh/config",
            "home/.aws/credentials",
            "src/\u{1b}[31mx",
            too_long.as_str(),
        ] {
            let stored = Sanitized::new(observation(refused), &s()).into_inner();
            assert_eq!(stored.file_path, None, "{refused:?}");
        }
    }

    #[test]
    fn observation_boundary_caps_after_sanitizing_without_splitting_utf8() {
        let raw = NewObservation {
            occurred_at: None,
            session_id: SessionId::new(),
            workspace_id: WorkspaceId::new(),
            project_id: ProjectId::new(),
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: "large prompt".into(),
            body: format!(
                "OPENAI_API_KEY=sk-{} {} TAIL_SENTINEL",
                "a".repeat(40),
                "é".repeat(OBSERVATION_BODY_MAX_BYTES)
            ),
            importance: 8,
            file_path: None,
            trust_class: None,
        };
        let scrubbed = Sanitized::new(raw, &s()).into_inner();
        assert!(scrubbed.body.len() <= OBSERVATION_BODY_MAX_BYTES);
        assert!(scrubbed.body.contains("[REDACTED:"));
        // Head-tail truncation preserves the tail sentinel so the LLM
        // consolidator sees both the start and the end of the original body.
        assert!(scrubbed.body.contains("TAIL_SENTINEL"));
        assert!(scrubbed.body.contains("[truncated"));
    }

    /// Regression for #980: a secret matched only by an operator's
    /// `[sanitize] extra_patterns` rule must be redacted in the title even
    /// when the raw title is long enough to need the 80-char cap — proving
    /// `Sanitized::new` scrubs `title` before truncating it, the same order
    /// the body already used. See `issue_980_user_prompt_title_is_sanitized_
    /// before_truncated` in `ai-memory-hooks::router` for the full pipeline
    /// (payload extraction -> router -> here) this guards end to end.
    #[test]
    fn title_is_scrubbed_before_the_80_char_cap_runs() {
        let sanitizer = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![r"CANARY-[0-9]{20,}".to_string()],
            allowlist: Vec::new(),
        })
        .unwrap();
        let secret = format!("CANARY-{}", "9".repeat(25));
        let raw = NewObservation {
            occurred_at: None,
            session_id: SessionId::new(),
            workspace_id: WorkspaceId::new(),
            project_id: ProjectId::new(),
            kind: ObservationKind::UserPrompt,
            extension: None,
            source_event: None,
            title: format!("{} {secret}", "x".repeat(70)),
            body: String::new(),
            importance: 5,
            file_path: None,
            trust_class: None,
        };
        let scrubbed = Sanitized::new(raw, &sanitizer).into_inner();
        assert!(
            !scrubbed.title.contains(&secret),
            "raw secret survived scrub+cap: {:?}",
            scrubbed.title
        );
        assert!(
            scrubbed.title.contains("REDACT"),
            "title lost all trace of redaction: {:?}",
            scrubbed.title
        );
        assert!(scrubbed.title.chars().count() <= 80);
    }

    #[test]
    fn atx_heading_markers_are_stripped_and_anything_else_is_kept() {
        for (line, want) in [
            ("# AUDITORIA SEMANAL — logs", "AUDITORIA SEMANAL — logs"),
            ("###### six", "six"),
            ("   ## indented", "indented"),
            ("#\ttab", "tab"),
            ("## closed ##", "closed"),
            ("# C# tips", "C# tips"),
            ("# issue #42", "issue #42"),
            ("#", ""),
            ("# ##", ""),
            ("#hashtag", "#hashtag"),
            ("####### seven", "####### seven"),
            ("fix #3005", "fix #3005"),
            ("plain", "plain"),
        ] {
            assert_eq!(strip_atx_heading(line), want, "{line:?}");
        }
    }

    #[test]
    fn utf8_truncation_reserves_the_ellipsis_inside_the_cap() {
        let truncated = truncate_utf8_bytes("abcééé", 7);
        assert_eq!(truncated, "abc…");
        assert_eq!(truncated.len(), 6);
        assert_eq!(truncate_utf8_bytes("unchanged", 9), "unchanged");
        assert!(truncate_utf8_bytes("large", 2).is_empty());
    }

    /// Moved from `ai-memory-hooks::payload` (see #980): the char-count cap
    /// and ellipsis behaviour are unchanged from the original
    /// `payload::truncate_for_title`, only *where* and *when* it runs moved.
    #[test]
    fn title_truncation_caps_at_80_chars_with_ellipsis() {
        let short = "a short title";
        assert_eq!(truncate_for_title(short), short);

        let exactly_80 = "x".repeat(80);
        assert_eq!(truncate_for_title(&exactly_80), exactly_80);

        let long = "x".repeat(200);
        let truncated = truncate_for_title(&long);
        assert_eq!(truncated.chars().count(), 80);
        assert!(truncated.ends_with('…'));
        assert_eq!(&truncated[..79], &"x".repeat(79));
    }

    /// Char-count truncation must never split a multi-byte code point, even
    /// though it counts *characters*, not bytes, unlike [`truncate_utf8_bytes`].
    #[test]
    fn title_truncation_is_utf8_safe_on_multibyte_input() {
        // 100 é's (each 2 bytes in UTF-8): a byte-oriented cap at 80 would
        // risk landing mid-codepoint; a char-oriented cap never can.
        let input = "é".repeat(100);
        let truncated = truncate_for_title(&input);
        assert_eq!(truncated.chars().count(), 80);
        assert!(truncated.ends_with('…'));
        // Every remaining char before the ellipsis is a complete `é`.
        assert!(
            truncated[..truncated.len() - '…'.len_utf8()]
                .chars()
                .all(|c| c == 'é')
        );
        // The string is valid UTF-8 by construction (it's a `String`), but
        // assert the byte length is exactly what 79 `é`s + one `…` costs,
        // as a belt-and-suspenders check that nothing was sliced mid-byte.
        assert_eq!(truncated.len(), 79 * 'é'.len_utf8() + '…'.len_utf8());
    }

    #[test]
    fn head_tail_truncation_preserves_head_and_tail() {
        let input = format!("HEAD{}TAIL", "x".repeat(200));
        let truncated = truncate_utf8_bytes_head_tail(&input, 128);
        assert!(truncated.starts_with("HEAD"));
        assert!(truncated.ends_with("TAIL"));
        assert!(truncated.contains("[truncated"));
        assert!(truncated.len() <= 128);
    }

    #[test]
    fn head_tail_truncation_short_input_unchanged() {
        let input = "short body";
        assert_eq!(truncate_utf8_bytes_head_tail(input, 128), "short body");
    }

    #[test]
    fn head_tail_truncation_small_budget_falls_back_to_head_only() {
        let input = "HEADxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxTAIL";
        let truncated = truncate_utf8_bytes_head_tail(input, 32);
        assert!(truncated.ends_with('…'));
        assert!(!truncated.contains("TAIL"));
    }

    #[test]
    fn head_tail_truncation_no_split_on_utf8_boundary() {
        let input = format!("H{}T", "é".repeat(200));
        let truncated = truncate_utf8_bytes_head_tail(&input, 128);
        // Must not split a code point — the tail should start at a char
        // boundary and the result must be valid UTF-8.
        assert!(std::str::from_utf8(truncated.as_bytes()).is_ok());
        assert!(truncated.ends_with('T'));
    }

    /// Cutting from the two ends of a text stores exactly what cutting the
    /// whole text stores, marker count included, for ASCII and for
    /// multibyte text whose window edges fall inside a code point.
    #[test]
    fn head_tail_around_matches_a_cut_of_the_whole_text() {
        for (text, window) in [
            (format!("HEAD{}TAIL", "x".repeat(5_000)), 1_000),
            (format!("H{}T", "é".repeat(5_000)), 1_002),
            (format!("start {} 末尾", "語".repeat(4_000)), 998),
        ] {
            let head = &text[..text.floor_char_boundary(window)];
            let tail = &text[text.ceil_char_boundary(text.len() - window)..];
            let skipped = text.len() - head.len() - tail.len();
            assert_eq!(
                truncate_utf8_bytes_head_tail_around(head, skipped, tail, 512),
                truncate_utf8_bytes_head_tail(&text, 512),
                "window {window} over {} bytes",
                text.len()
            );
        }
    }

    #[test]
    fn head_tail_around_counts_the_skipped_middle() {
        let cut = truncate_utf8_bytes_head_tail_around(
            &format!("HEAD{}", "a".repeat(300)),
            10_000,
            &format!("{}TAIL", "b".repeat(300)),
            128,
        );
        assert!(cut.starts_with("HEAD"));
        assert!(cut.ends_with("TAIL"));
        assert!(cut.len() <= 128);
        // 40 bytes kept from each 304-byte end: 264 + 10,000 + 264 left out.
        assert!(cut.contains("[truncated 10528 bytes]"), "{cut}");
    }

    #[test]
    fn head_tail_around_without_a_gap_is_a_plain_head_tail_cut() {
        assert_eq!(
            truncate_utf8_bytes_head_tail_around("short ", 0, "body", 128),
            "short body"
        );
        let joined = format!("HEAD{}TAIL", "x".repeat(200));
        assert_eq!(
            truncate_utf8_bytes_head_tail_around(&joined[..100], 0, &joined[100..], 128),
            truncate_utf8_bytes_head_tail(&joined, 128)
        );
    }

    #[test]
    fn head_tail_around_small_budget_falls_back_to_head_only() {
        let cut = truncate_utf8_bytes_head_tail_around(
            "HEADxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            50,
            "TAIL",
            32,
        );
        assert!(cut.ends_with('…'));
        assert!(!cut.contains("TAIL"));
    }

    #[test]
    fn extra_patterns_compile_and_apply() {
        let cfg = SanitizeConfig {
            extra_patterns: vec![r"CANARY-[0-9]+".to_string()],
            allowlist: vec![],
        };
        let sn = Sanitizer::new(&cfg).unwrap();
        let out = sn.scrub("found CANARY-42 here");
        assert!(out.contains("[REDACTED:"));
    }

    #[test]
    fn has_extra_patterns_reports_operator_rules() {
        assert!(!Sanitizer::builtin().has_extra_patterns());

        let allowlist_only = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["PROJECT_TOKEN_PUBLIC".to_string()],
        })
        .unwrap();
        assert!(!allowlist_only.has_extra_patterns());

        let with_extra = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![r"CANARY-[0-9]+".to_string()],
            allowlist: vec![],
        })
        .unwrap();
        assert!(with_extra.has_extra_patterns());
    }

    /// Typed labels let a later reader distinguish secret kinds without
    /// reconstructing them from context — the point of P1.
    #[test]
    fn typed_labels_identify_the_secret_kind() {
        let out = s().scrub("token=ghp_FAKEfakeFAKEfakeFAKEfake012345678");
        assert!(out.contains("[REDACTED:github_token]"), "got: {out}");

        let out = s().scrub("jwt=eyJFAKEfakeFAKEfake.eyJFAKEfakeFAKEfake.FAKEfakeFAKEfakeFAKEfake");
        assert!(out.contains("[REDACTED:jwt]"), "got: {out}");

        let out = s().scrub("OPENAI_API_KEY=sk-leak-1234567890abcdef");
        assert!(out.contains("[REDACTED:env_secret]"), "got: {out}");
    }

    #[test]
    fn extra_pattern_match_is_labeled_custom() {
        let cfg = SanitizeConfig {
            extra_patterns: vec![r"CANARY-[0-9]+".to_string()],
            allowlist: vec![],
        };
        let sn = Sanitizer::new(&cfg).unwrap();
        let out = sn.scrub("found CANARY-42 here");
        assert_eq!(out, "found [REDACTED:custom] here");
    }

    /// The value character class excludes `[`, so an already-labeled marker
    /// cannot be swallowed by a later pattern and lose its kind.
    #[test]
    fn double_scrub_is_idempotent() {
        let once = s().scrub("token=ghp_FAKEfakeFAKEfakeFAKEfake012345678");
        assert!(once.contains("[REDACTED:github_token]"));
        let twice = s().scrub(&once);
        assert_eq!(once, twice);
    }

    #[test]
    fn invalid_extra_pattern_errors() {
        let cfg = SanitizeConfig {
            extra_patterns: vec!["[unterminated".to_string()],
            allowlist: vec![],
        };
        assert!(Sanitizer::new(&cfg).is_err());
    }

    #[test]
    fn allowlist_substring_survives_redaction() {
        // The generic env-var pattern would match this, but the
        // allowlist exempts spans containing "PROJECT_TOKEN".
        let cfg = SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["PROJECT_TOKEN_PUBLIC".to_string()],
        };
        let sn = Sanitizer::new(&cfg).unwrap();
        let out = sn.scrub("we use PROJECT_TOKEN_PUBLIC=abc internally");
        assert!(
            out.contains("PROJECT_TOKEN_PUBLIC"),
            "allowlist span should survive; got: {out}"
        );
    }

    /// One line of a fake key body. Short on purpose: a complete fake block
    /// stays under the length the secret scanner's private-key rule needs.
    const FAKE_KEY_LINE: &str = "b3BlbnNzaC1rZXktdjEAAAAA";

    /// A string list from the shared vectors. An entry may be an array of
    /// parts joined at run time, so a registry token shape (GitLab, npm, PyPI)
    /// never sits in the fixture as one credential-shaped literal.
    fn shared_vector_strings(vectors: &serde_json::Value, key: &str) -> Vec<String> {
        vectors[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| match value.as_array() {
                Some(parts) => parts.iter().map(|part| part.as_str().unwrap()).collect(),
                None => value.as_str().unwrap().to_string(),
            })
            .collect()
    }

    /// The client scrub is held to every shared vector, so a built-in rule
    /// with no vector is a rule the client is free to lack: that is how the
    /// client fell behind the Stripe, Google, Slack, JWT, URL-credential and
    /// env-assignment rules (#2963). Every rule here must match at least one
    /// shared input; adding a rule means adding its vector, which then fails
    /// the client's copy of `shared_sanitizer_vectors_hold` until the client
    /// redacts it too.
    #[test]
    fn every_builtin_rule_has_a_shared_vector() {
        // Credential paths name where a credential lives, not the credential.
        // The client also runs its scrub over identities (`reject_sensitive`
        // on a cwd), so mirroring them would refuse every event of a session
        // started under `~/.ssh`; the server still redacts them on delivery.
        const SERVER_ONLY: &[&str] = &["credential_path"];
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/sanitizer_vectors.json"
        ))
        .unwrap();
        let mut inputs = shared_vector_strings(&vectors, "credentials");
        for key in ["credential_fields", "key_blocks"] {
            for vector in vectors[key].as_array().unwrap() {
                inputs.push(vector["input"].as_str().unwrap().to_string());
            }
        }
        let mut missing = Vec::new();
        for (pattern, label) in BUILTIN_PATTERNS {
            if SERVER_ONLY.contains(label) {
                continue;
            }
            let rule = Regex::new(pattern).unwrap();
            if !inputs.iter().any(|input| rule.is_match(input)) {
                missing.push(format!("{label}: {pattern}"));
            }
        }
        assert!(
            missing.is_empty(),
            "built-in rules with no vector in tests/fixtures/sanitizer_vectors.json:\n{}",
            missing.join("\n")
        );
    }

    /// The vectors the client companion's scrub runs too
    /// (`companions/ai-memory-client`), so the two copies cannot drift.
    #[test]
    fn shared_sanitizer_vectors_hold() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/sanitizer_vectors.json"
        ))
        .unwrap();
        let strings = |key: &str| shared_vector_strings(&vectors, key);
        for secret in strings("credentials") {
            let (head, tail) = secret.split_at(secret.len() / 2);
            for invisible in strings("invisibles") {
                let out = s().scrub(&format!("key {head}{invisible}{tail} end"));
                assert!(
                    out.contains("[REDACTED:") && !out.contains(head) && !out.contains(tail),
                    "{invisible:?} inside {secret}: {out:?}"
                );
                assert!(out.starts_with("key ") && out.ends_with(" end"), "{out:?}");
            }
        }
        for field in vectors["credential_fields"].as_array().unwrap() {
            let input = field["input"].as_str().unwrap();
            let out = s().scrub(input);
            assert!(
                out.contains("[REDACTED:") && !out.contains(field["secret"].as_str().unwrap()),
                "{input:?} -> {out:?}"
            );
            for kept in field["kept"].as_array().into_iter().flatten() {
                assert!(out.contains(kept.as_str().unwrap()), "{input:?} -> {out:?}");
            }
        }
        let body_line = vectors["key_body_line"].as_str().unwrap();
        for block in vectors["key_blocks"].as_array().unwrap() {
            let input = block["input"].as_str().unwrap();
            let out = s().scrub(input);
            assert!(
                out.contains("[REDACTED:private_key]") && !out.contains(body_line),
                "{input:?} -> {out:?}"
            );
            for kept in block["kept"].as_array().unwrap() {
                assert!(out.contains(kept.as_str().unwrap()), "{input:?} -> {out:?}");
            }
        }
        for text in strings("unchanged") {
            assert_eq!(s().scrub(&text), text);
        }
    }

    #[test]
    fn invisible_character_inside_an_operator_pattern_match_is_redacted() {
        let sn = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![r"CANARY-[0-9]{6}".to_string()],
            allowlist: vec![],
        })
        .unwrap();
        assert_eq!(
            sn.scrub("found CANARY-12\u{200b}3456 here"),
            "found [REDACTED:custom] here"
        );
    }

    /// An invisible character neither breaks an allowlist entry (the span is
    /// still exempt) nor lets a secret that is not allowlisted through.
    #[test]
    fn invisible_characters_neither_break_nor_bypass_the_allowlist() {
        let sn = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["KEEP_ME".to_string()],
        })
        .unwrap();
        for kept in [
            "SERVICE_TOKEN=KEEP_ME_visible_value",
            "SERVICE_TOKEN=KEEP\u{200b}_ME_visible_value",
        ] {
            assert_eq!(sn.scrub(kept), kept, "allowlisted span must survive");
        }
        let out = sn.scrub("SERVICE_TOKEN=s3cretva\u{200b}lue0123");
        assert!(
            out.contains("[REDACTED:env_secret]") && !out.contains("lue0123"),
            "a secret without the allowlist entry must still be redacted: {out:?}"
        );
    }

    #[test]
    fn characters_that_hide_text_are_stripped() {
        let hidden: String = "hidden note"
            .chars()
            .map(|c| char::from_u32(0xe0000 + u32::from(c)).unwrap())
            .collect();
        let out = s().scrub(&format!("visible{hidden} text"));
        assert_eq!(out, "visible text");

        assert_eq!(s().scrub("a\u{2062}b\u{feff}c"), "abc");
        // A flag start with no cancel tag is not a flag: its tags go.
        assert_eq!(s().scrub("\u{1f3f4}\u{e0067}\u{e0062} x"), "\u{1f3f4} x");
    }

    #[test]
    fn pgp_private_key_block_is_redacted() {
        let block = format!(
            "before\n-----BEGIN PGP PRIVATE KEY BLOCK-----\nVersion: 1\n\n\
             {FAKE_KEY_LINE}\n-----END PGP PRIVATE KEY BLOCK-----\nafter"
        );
        assert_eq!(s().scrub(&block), "before\n[REDACTED:private_key]\nafter");
    }

    #[test]
    fn private_key_block_without_an_end_line_is_redacted() {
        let line = FAKE_KEY_LINE;
        for (input, expected) in [
            (
                format!("$ head -3 key.pem\n-----BEGIN PRIVATE KEY-----\n{line}\n{line}\n$ ls"),
                "$ head -3 key.pem\n[REDACTED:private_key]\n$ ls".to_string(),
            ),
            (
                format!("-----BEGIN RSA PRIVATE KEY-----\r\n{line}\r\n{line}\r\n"),
                "[REDACTED:private_key]\r\n".to_string(),
            ),
            (
                format!(r#"{{"stdout":"-----BEGIN OPENSSH PRIVATE KEY-----\n{line}\n{line}"}}"#),
                r#"{"stdout":"[REDACTED:private_key]"}"#.to_string(),
            ),
            (
                format!(
                    "  -----BEGIN EC PRIVATE KEY-----\n  {line}\n  {}",
                    &line[..20]
                ),
                "  [REDACTED:private_key]".to_string(),
            ),
            (
                format!(
                    "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\
                     DEK-Info: AES-128-CBC,0123456789ABCDEF\n\n{line}\n"
                ),
                "[REDACTED:private_key]\n".to_string(),
            ),
        ] {
            assert_eq!(s().scrub(&input), expected, "input: {input:?}");
        }
    }

    /// A key body line can contain `eyJ…`, which a token rule would redact
    /// in part, leaving the rest of the key unrecognizable to the key rules.
    #[test]
    fn key_rules_run_before_token_rules_can_split_a_key_body() {
        let first = format!("MIIEeyJ{}", "A".repeat(50));
        let input = format!("-----BEGIN PRIVATE KEY-----\n{first}\n{FAKE_KEY_LINE}\n");
        assert_eq!(s().scrub(&input), "[REDACTED:private_key]\n");
    }

    #[test]
    fn allowlist_never_exempts_a_private_key() {
        let sn = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["b3Bl".to_string()],
        })
        .unwrap();
        let complete =
            format!("-----BEGIN PRIVATE KEY-----\n{FAKE_KEY_LINE}\n-----END PRIVATE KEY-----");
        assert_eq!(sn.scrub(&complete), "[REDACTED:private_key]");
        let unterminated = format!("-----BEGIN PRIVATE KEY-----\n{FAKE_KEY_LINE}\n");
        assert_eq!(sn.scrub(&unterminated), "[REDACTED:private_key]\n");
    }

    /// The issue's example (#2704): `credential = keychain` reads as an
    /// auth header, though the note names no secret.
    const REVIEWED_NOTE: &str =
        "before a merge, run the check script (git credential = keychain helper, read-only)";

    #[test]
    fn extra_allowlist_keeps_reviewed_text_for_that_copy_only() {
        let base = Sanitizer::builtin();
        assert!(base.scrub(REVIEWED_NOTE).contains("[REDACTED:auth_header]"));

        let exempt = base.with_extra_allowlist(&["credential = keychain".to_string()]);
        assert_eq!(exempt.scrub(REVIEWED_NOTE), REVIEWED_NOTE);
        // The copy leaves the sanitizer it came from as it was.
        assert!(base.scrub(REVIEWED_NOTE).contains("[REDACTED:auth_header]"));
        // An unrelated secret in the same text is still redacted.
        let token = "token=ghp_FAKEfakeFAKEfakeFAKEfake012345678";
        assert_eq!(exempt.scrub(token), "token=[REDACTED:github_token]");
    }

    #[test]
    fn extra_allowlist_drops_blank_entries_and_never_exempts_a_private_key() {
        let base = Sanitizer::builtin();
        let blank = base.with_extra_allowlist(&[String::new(), "  ".to_string()]);
        assert_eq!(blank.scrub(REVIEWED_NOTE), base.scrub(REVIEWED_NOTE));

        let key = format!(
            "{}\n{FAKE_KEY_LINE}\n{}",
            concat!("-----BEGIN ", "PRIVATE KEY-----"),
            concat!("-----END ", "PRIVATE KEY-----"),
        );
        let exempt = base.with_extra_allowlist(&["b3Bl".to_string()]);
        assert_eq!(exempt.scrub(&key), "[REDACTED:private_key]");
    }

    #[test]
    fn exemption_report_counts_kept_kinds_and_names_unmatched_entries() {
        let base = Sanitizer::builtin();
        let key = format!(
            "{}\n{FAKE_KEY_LINE}\n{}",
            concat!("-----BEGIN ", "PRIVATE KEY-----"),
            concat!("-----END ", "PRIVATE KEY-----"),
        );
        let texts = [REVIEWED_NOTE, key.as_str(), "plain title"];
        let entries = [
            "credential = keychain".to_string(),
            "b3Bl".to_string(),
            "not in any text".to_string(),
        ];
        let report = base.exemption_report(&entries, &texts);
        assert_eq!(report.kept, vec![("auth_header", 1)]);
        // A private key cannot be exempted, so its entry keeps nothing.
        assert_eq!(report.unmatched, vec!["b3Bl", "not in any text"]);

        let none = base.exemption_report(&["credential = keychain".to_string()], &["no match"]);
        assert!(none.kept.is_empty());
        assert_eq!(none.unmatched, vec!["credential = keychain"]);
    }

    #[test]
    fn exemption_report_rejects_cascaded_redactions_that_do_not_reduce_total_markers() {
        // Allowing an outer or prefix fragment skips one rule only for another
        // tier or overlapping rule to redact the secret anyway: total
        // `[REDACTED:...]` count does not decrease, so the entry must be
        // reported as unmatched with zero kept redactions.
        let base = Sanitizer::builtin();
        for (entry, text) in [
            (
                "Bearer",
                "Authorization: Bearer sk-FAKEfakeFAKEfakeFAKEfake123456",
            ),
            (
                "prefix_",
                "Authorization: prefix_sk-FAKEfakeFAKEfakeFAKEfake123456",
            ),
            (
                "OPENAI_API_KEY",
                "OPENAI_API_KEY=sk-FAKEfakeFAKEfakeFAKEfake123456",
            ),
        ] {
            let report = base.exemption_report(&[entry.to_string()], &[text]);
            assert_eq!(report.unmatched, vec![entry], "{text}");
            assert!(report.kept.is_empty(), "{text}: {:?}", report.kept);
        }
    }

    #[test]
    fn validate_allow_text_enforces_count_length_ignorable_control_and_alphanumeric_bounds() {
        assert_eq!(
            validate_allow_text(&[
                "credential = keychain".to_string(),
                "credential\u{200b} = keychain".to_string(),
            ]),
            Ok(vec!["credential = keychain".to_string()])
        );

        // Blank or zero-width-only entries.
        for blank in ["", "   ", "\u{200b}\u{200c}\u{feff}", "  \u{200b}  "] {
            assert_eq!(
                validate_allow_text(&[blank.to_string()]),
                Err(AllowTextError::Blank),
                "{blank:?}"
            );
        }

        // Control and bidi-override characters.
        for ctrl in [
            "cred\nkeychain",
            "cred\rkeychain",
            "cred\0keychain",
            "cred\tkeychain",
            "cred\x1b[31mkey",
            "cred\u{202e}keychain",
        ] {
            assert_eq!(
                validate_allow_text(&[ctrl.to_string()]),
                Err(AllowTextError::ControlChar),
                "{ctrl:?}"
            );
        }

        // Trimmed non-ignorable length must be 4..=256 bytes and >= 4 chars.
        for short_or_long in [
            "sk-",
            "   abc   ",
            "ab\u{200b}\u{200b}\u{200b}",
            "aé", // 3 bytes, 2 chars
            "éé", // 4 bytes, 2 chars (< 4 chars)
            &"a".repeat(257),
            &format!("{}abcd", " ".repeat(253)),
        ] {
            assert_eq!(
                validate_allow_text(&[short_or_long.to_string()]),
                Err(AllowTextError::LengthOutOfBounds),
                "{short_or_long:?}"
            );
        }

        // At least one ASCII alphanumeric character is required.
        for non_alnum in ["====", ": == :", "----", "éééé", "🔑🔑🔑🔑"] {
            assert_eq!(
                validate_allow_text(&[non_alnum.to_string()]),
                Err(AllowTextError::MissingAsciiAlphanumeric),
                "{non_alnum:?}"
            );
        }

        // At most 16 unique entries; duplicates within 16 collapse cleanly.
        let sixteen: Vec<String> = (0..16).map(|i| format!("token_{i:02}")).collect();
        let mut with_dups = sixteen.clone();
        with_dups.push("token_00".to_string());
        assert_eq!(validate_allow_text(&with_dups), Ok(sixteen.clone()));

        let mut seventeen = sixteen;
        seventeen.push("token_16".to_string());
        assert_eq!(
            validate_allow_text(&seventeen),
            Err(AllowTextError::TooManyEntries)
        );
    }

    #[test]
    fn blank_allowlist_entries_are_ignored() {
        let input = "token=ghp_FAKEfakeFAKEfakeFAKEfake012345678";
        let sn = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec![String::new(), "   ".to_string()],
        })
        .unwrap();
        assert_eq!(sn.scrub(input), "token=[REDACTED:github_token]");

        // Control: a real entry still exempts its span.
        let sn = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["ghp_FAKE".to_string()],
        })
        .unwrap();
        assert_eq!(sn.scrub(input), input);
    }

    /// JSON is the shape most captured tool payloads arrive in, and the
    /// quote before the value used to put it outside the value class, so the
    /// same secret was redacted in YAML and stored verbatim in JSON.
    #[test]
    fn scrubs_secret_values_in_json() {
        for raw in [
            r#"{"db_password":"correct-horse-battery"}"#,
            r#"{"password": "hunter2hunter2"}"#,
            r#""api_key": "FAKEfake0123456789abcdef""#,
            r#"{"client-token":"FAKEfake0123456789"}"#,
        ] {
            let out = s().scrub(raw);
            assert!(
                out.contains("[REDACTED:"),
                "JSON-quoted secret must be redacted: {raw} -> {out}"
            );
        }
    }

    /// A tool result stored as compact JSON carries the printed file with its
    /// quotes, newlines and tabs escaped. The same secrets unescaped are
    /// covered above; here each sits inside a Claude Code Bash `tool_response`
    /// string (#1963).
    #[test]
    fn scrubs_secret_values_inside_an_escaped_json_tool_result() {
        // Fixtures are FAKE shapes, not real values.
        let s = s();
        for (raw, secret) in [
            (
                r#"{"stdout":"{\"db_password\": \"correct-horse-battery\"}\n","stderr":"","interrupted":false}"#,
                "correct-horse-battery",
            ),
            (
                r#"{"stdout":"{\"OPENAI_API_KEY\": \"FAKEfake0123456789abcd\"}\n"}"#,
                "FAKEfake0123456789abcd",
            ),
            (
                r#"{"stdout":"password = \"correct-horse-battery\"\n"}"#,
                "correct-horse-battery",
            ),
            (
                r#"{"stdout":"{\"Authorization\": \"Basic YWRtaW46c2VjcmV0cGFzc3dvcmQ=\"}\n"}"#,
                "YWRtaW46c2VjcmV0cGFzc3dvcmQ=",
            ),
            (
                r#"{"stdout":"{\u0022api_key\u0022: \u0022FAKEfake0123456789abcdef\u0022}"}"#,
                "FAKEfake0123456789abcdef",
            ),
            // JSON inside a JSON string inside the printed file.
            (
                r#"{"stdout":"{\"env\": \"{\\\"db_password\\\":\\\"correct-horse-battery\\\"}\"}\n"}"#,
                "correct-horse-battery",
            ),
            // Line two of a `.env`: the escaped newline is the word boundary
            // the case-sensitive rules need.
            (
                r#"{"stdout":"DB_HOST=localhost\nLITESTREAM_ACCESS_KEY_ID=fake0000fake0000fake0000fake0000\n"}"#,
                "fake0000fake0000fake0000fake0000",
            ),
            (
                r#"{"stdout":"region=us-east-1\nAKIAFAKEFAKEFAKEFAKE\n"}"#,
                "AKIAFAKEFAKEFAKEFAKE",
            ),
            // A tab between header name and value, as `curl -v` prints it.
            (
                r#"{"stdout":"> X-Api-Key:\tFAKEfake0123456789abcdef\n"}"#,
                "FAKEfake0123456789abcdef",
            ),
        ] {
            let out = s.scrub(raw);
            assert!(
                out.contains("[REDACTED:") && !out.contains(secret),
                "escaped JSON secret must be redacted: {raw} -> {out}"
            );
        }
    }

    /// The view hands the rules the real line break, so a value stops at the
    /// end of its line instead of swallowing the rest of the result, and a
    /// match that ends on an escape covers the whole escape.
    #[test]
    fn a_redaction_inside_an_escaped_json_tool_result_keeps_the_rest() {
        let s = s();
        assert_eq!(
            s.scrub(
                r#"{"stdout":"DB_PASSWORD=hunter2hunter2\nPORT=5432\n","stderr":"","interrupted":false}"#
            ),
            r#"{"stdout":"[REDACTED:auth_header]\nPORT=5432\n","stderr":"","interrupted":false}"#
        );
        assert_eq!(
            s.scrub(r#"{"stdout":"{\"db_password\": \"correct-horse-battery\/\"}"}"#),
            r#"{"stdout":"{\"[REDACTED:auth_header]\"}"}"#
        );
    }

    /// Compact JSON has no whitespace for a `KEY=value` rule's value to stop
    /// at, so a quoted value ends at its closing quote; otherwise the
    /// redaction runs to the end of the stored result and leaves invalid JSON.
    #[test]
    fn a_quoted_secret_in_compact_json_stops_at_its_closing_quote() {
        // Fixtures are FAKE shapes, not real values.
        let s = s();
        for (raw, secret) in [
            (
                r#"{"stdout":"{\"db_password\":\"correct-horse-battery\"}","stderr":"","interrupted":false}"#,
                "correct-horse-battery",
            ),
            (
                r#"{"stdout":"{\"DB_PASSWORD\":\"AKIAFAKEFAKEFAKEFAKE\"}","stderr":"","interrupted":false}"#,
                "AKIAFAKEFAKEFAKEFAKE",
            ),
            (
                r#"{"stdout":"{\"db_password\":\"sk-FAKEfake0123456789abcdef\"}","stderr":"","interrupted":false}"#,
                "sk-FAKEfake0123456789abcdef",
            ),
            (
                r#"{"stdout":"{\"SESSION_SECRET\":\"short\"}","stderr":"","interrupted":false}"#,
                "short",
            ),
            (
                r#"{"stdout":"{\"env\":\"{\\\"DB_PASSWORD\\\":\\\"correct-horse-battery\\\"}\"}","stderr":"","interrupted":false}"#,
                "correct-horse-battery",
            ),
            (
                r#"{"stdout":"{\"DB_PASSWORD\":\"a\\\"b\\\\c-correct-horse\"}","stderr":"","interrupted":false}"#,
                "correct-horse",
            ),
        ] {
            let out = s.scrub(raw);
            assert!(
                out.contains("[REDACTED:") && !out.contains(secret),
                "secret must be redacted: {raw} -> {out}"
            );
            let parsed: serde_json::Value = serde_json::from_str(&out)
                .unwrap_or_else(|e| panic!("redaction broke the JSON ({e}): {raw} -> {out}"));
            assert_eq!(parsed["interrupted"], false, "{raw} -> {out}");
        }
        // The same rule over plain text: a quoted value with spaces is
        // redacted whole instead of up to its first space.
        let out = s.scrub("DB_PASSWORD=\"correct horse battery\"\nPORT=5432");
        assert_eq!(out, "[REDACTED:env_secret]\"\nPORT=5432");
    }

    /// Single-quoted `env_secret` assignments previously fell through to `\S+`,
    /// leaking everything after the first space and consuming trailing fields
    /// of compact single-quoted dicts (#3071).
    #[test]
    fn scrubs_single_quoted_env_secret_values() {
        // Low-entropy fake fixtures so secret scanners see no credential-shaped literal.
        let s = s();
        for (input, expected) in [
            (
                "OPENAI_API_KEY='first word second word'\nPORT=3000",
                "[REDACTED:env_secret]'\nPORT=3000",
            ),
            (
                "{'OPENAI_API_KEY':'fakeval0123','host':'example.com'}",
                "{'[REDACTED:env_secret]','host':'example.com'}",
            ),
            (
                "STRIPE_SECRET='first word second word'\nPORT=3000",
                "[REDACTED:env_secret]'\nPORT=3000",
            ),
            (
                "{'STRIPE_SECRET':'fakeval0123','port':5432}",
                "{'[REDACTED:env_secret]','port':5432}",
            ),
            (
                "DB_PASSWORD='correct horse battery'\nPORT=5432",
                "[REDACTED:env_secret]'\nPORT=5432",
            ),
            (
                "GPG_PASSPHRASE='first word second word'\nPORT=5432",
                "[REDACTED:env_secret]'\nPORT=5432",
            ),
            (
                "{'RELEASE_SIGNING_KEY':'fakeval0123','host':'example.com'}",
                "{'[REDACTED:env_secret]','host':'example.com'}",
            ),
            (
                "secret_key_base = 'first word second word'\nPORT=3000",
                "[REDACTED:env_secret]'\nPORT=3000",
            ),
            (
                "{'secret_key_base':'fakeval0123','port':4000}",
                "{'[REDACTED:env_secret]','port':4000}",
            ),
            (
                "OPENAI_API_KEY='abc\\'def ghi'\nPORT=3000",
                "[REDACTED:env_secret]'\nPORT=3000",
            ),
            (
                "OPENAI_API_KEY='abc'\\''def ghi'\nPORT=3000",
                "[REDACTED:env_secret]'\nPORT=3000",
            ),
            (
                "OPENAI_API_KEY='abc'\\''def'\nPORT=3000",
                "[REDACTED:env_secret]'\nPORT=3000",
            ),
            ("OPENAI_API_KEY='abc'SECRETTAIL", "[REDACTED:env_secret]"),
            (
                "OPENAI_API_KEY='abc'SECRETTAIL'more",
                "[REDACTED:env_secret]",
            ),
        ] {
            assert_eq!(s.scrub(input), expected, "{input}");
        }
        // Inside compact JSON, single-quoted values stop before the closing
        // quote and keep the outer JSON valid.
        for (raw, secret, kept) in [
            (
                r#"{"stdout":"OPENAI_API_KEY='first word second word'\nPORT=3000","stderr":"","interrupted":false}"#,
                "second word",
                r"\nPORT=3000",
            ),
            (
                r#"{"stdout":"{'OPENAI_API_KEY':'fakeval0123','host':'db'}","stderr":"","interrupted":false}"#,
                "fakeval0123",
                "'host':'db'",
            ),
        ] {
            let out = s.scrub(raw);
            assert!(
                out.contains("[REDACTED:env_secret]'") && !out.contains(secret),
                "secret must be redacted: {raw} -> {out}"
            );
            assert!(out.contains(kept), "{raw} -> {out}");
            let parsed: serde_json::Value = serde_json::from_str(&out)
                .unwrap_or_else(|e| panic!("redaction broke the JSON ({e}): {raw} -> {out}"));
            assert_eq!(parsed["interrupted"], false, "{raw} -> {out}");
        }
    }

    /// A single-quoted value glued to more text, at every JSON depth a tool
    /// call can reach: the glued part is still secret, and the quote that
    /// closes the surrounding JSON string is not part of it (#3071).
    #[test]
    fn single_quoted_env_secret_values_survive_json_nesting() {
        let s = s();
        for command in [
            r"export DB_PASSWORD='abc'",
            r"export DB_PASSWORD='abc'\''TAILSECRET'",
            r"export DB_PASSWORD='abc'\''two TAILSECRET'",
            r#"export DB_PASSWORD='abc'"'"'two TAILSECRET'"#,
            r#"export DB_PASSWORD='abc'"TAILSECRET""#,
            r#"export DB_PASSWORD='abc'\"TAILSECRET"#,
            r"export DB_PASSWORD='abc'\$TAILSECRET",
            r"export DB_PASSWORD='abc'$TAILSECRET",
            r"export DB_PASSWORD='two TAILSECRET'",
        ] {
            let mut text = command.to_owned();
            for depth in 0..3 {
                let out = s.scrub(&text);
                assert!(
                    out.contains("[REDACTED:env_secret]") && !out.contains("TAILSECRET"),
                    "depth {depth}: {text} -> {out}"
                );
                if depth > 0 {
                    let parsed: serde_json::Value = serde_json::from_str(&out)
                        .unwrap_or_else(|e| panic!("broke the JSON ({e}): {text} -> {out}"));
                    assert_eq!(parsed["z"], "kept", "{text} -> {out}");
                }
                text = serde_json::json!({ "command": text, "z": "kept" }).to_string();
            }
        }
    }

    /// Plain text with a literal escape (a dotenv multi-line value, a shell
    /// string with `\"`) reads differently through the decoded view, where
    /// the escape ends the value early. The view only ever widens a
    /// redaction: each one still covers at least what the plain text match
    /// covers.
    #[test]
    fn a_literal_escape_in_plain_text_never_shortens_a_redaction() {
        // Fixtures are FAKE shapes, not real values.
        let s = s();
        for (raw, tail) in [
            (
                r#"JWT_SECRET="firstHALF\nSECONDHALFsecret""#,
                "SECONDHALFsecret",
            ),
            (
                r#"export WEBHOOK_SECRET="abc\"SECONDHALFsecret""#,
                "SECONDHALFsecret",
            ),
            (
                r"STRIPE_SECRET_KEY=sk_live_FAKE\tSECONDHALFsecret",
                "SECONDHALFsecret",
            ),
            (r#"DB_PASSWORD="abc"SECRETTAIL"#, "SECRETTAIL"),
            (r#"DB_PASSWORD="abc"SECRETTAIL"more"#, "SECRETTAIL"),
        ] {
            let out = s.scrub(raw);
            assert!(
                out.contains("[REDACTED:") && !out.contains(tail),
                "tail of the secret stored in clear: {raw} -> {out}"
            );
        }
    }

    /// In a compact JSON line the escapes are JSON's own, so the view is
    /// exact there: the text as written must neither start a redaction
    /// inside an escape (`x\[REDACTED…]`) nor run an unquoted value past the
    /// escaped line break to the end of the result.
    #[test]
    fn a_secret_in_a_compact_json_line_keeps_the_rest_valid() {
        // Fixtures are FAKE shapes, not real values.
        let s = s();
        for (raw, secret, survivor) in [
            (
                r#"{"stdout":"DB_HOST=x\nDB_PASSWORD=hunter2hunter2\nPORT=5432\n","stderr":"","interrupted":false}"#,
                "hunter2hunter2",
                r"\nPORT=5432\n",
            ),
            (
                r#"{"stdout":"DB_HOST=x\nSTRIPE_SECRET=abcFAKEfake0123456789\nPORT=5432\n","stderr":"","interrupted":false}"#,
                "abcFAKEfake0123456789",
                r"\nPORT=5432\n",
            ),
            (
                r#"{"stdout":"STRIPE_SECRET=abcFAKEfake0123456789\nPORT=5432\n","stderr":"","interrupted":false}"#,
                "abcFAKEfake0123456789",
                r"\nPORT=5432\n",
            ),
            (
                r#"{"stdout":"x\napi_key: FAKEfake0123456789abcdef\nPORT=5432\n","stderr":"","interrupted":false}"#,
                "FAKEfake0123456789abcdef",
                r"\nPORT=5432\n",
            ),
            (
                r#"{"stdout":"{\"STRIPE_SECRET\":\"abcFAKEfake0123456789\",\"next\":\"keep\"}","stderr":"","interrupted":false}"#,
                "abcFAKEfake0123456789",
                r#",\"next\":\"keep\"}"#,
            ),
            // Scrubbed a second time: the marker is no secret to run past.
            (
                r#"{"stdout":"STRIPE_SECRET=[REDACTED:env_secret]\nPORT=5432\n","stderr":"","interrupted":false}"#,
                "STRIPE_SECRET",
                r"\nPORT=5432\n",
            ),
        ] {
            let out = s.scrub(raw);
            assert!(
                out.contains("[REDACTED:") && !out.contains(secret) && out.contains(survivor),
                "{raw} -> {out}"
            );
            let parsed: serde_json::Value = serde_json::from_str(&out)
                .unwrap_or_else(|e| panic!("redaction broke the JSON ({e}): {raw} -> {out}"));
            assert_eq!(parsed["interrupted"], false, "{raw} -> {out}");
        }
    }

    /// A body that is itself one line of JSON (a minified file, a JSON
    /// literal in a prompt) can hold a value whose escaped tab or line break
    /// is part of the secret. The view stops the value there; the rest of
    /// that JSON string is still redacted, and no further (#1974).
    #[test]
    fn a_secret_continued_past_an_escape_in_a_json_body_is_redacted_whole() {
        // Fixtures are FAKE shapes, not real values.
        let s = s();
        let deep = format!(
            "{}\"JWT_SECRET=firstHALF\\nSECONDHALFsecret\"{}",
            "[".repeat(200),
            "]".repeat(200)
        );
        for raw in [
            r#"{"JWT_SECRET":"firstHALF\nSECONDHALFsecret"}"#.to_string(),
            r#""JWT_SECRET=firstHALF\nSECONDHALFsecret""#.to_string(),
            r#"["STRIPE_SECRET_KEY=sk_live_FAKE\tSECONDHALFsecret"]"#.to_string(),
            r#"["JWT_SECRET=firstHALF\r\nSECONDHALFsecret","keep"]"#.to_string(),
            // Base64 padding is no `KEY=` line.
            r#""JWT_SECRET=firstHALF\nSECONDHALFsecretcmQ=""#.to_string(),
            deep,
        ] {
            let out = s.scrub(&raw);
            assert!(
                out.contains("[REDACTED:") && !out.contains("SECONDHALF"),
                "tail of the secret stored in clear: {raw} -> {out}"
            );
            // The key and its value are one match, so redacting a quoted
            // key's pair removes the `":"` between them, as it always has.
            if !raw.starts_with('{') {
                assert!(
                    serde_json::from_str::<serde::de::IgnoredAny>(&out).is_ok(),
                    "redaction broke the JSON: {raw} -> {out}"
                );
            }
            if raw.contains("keep") {
                assert!(out.contains(r#","keep"]"#), "{raw} -> {out}");
            }
        }
    }

    /// Compact JSON has no whitespace, so one plain match can span several
    /// `.env` lines and their secrets. Only each secret's own tail is
    /// extended; the lines between and after them survive (#1974).
    #[test]
    fn lines_between_secrets_in_a_compact_json_line_survive() {
        // Fixtures are FAKE shapes, not real values.
        let s = s();
        for (raw, secrets, survivors) in [
            (
                r#"{"stdout":"STRIPE_SECRET=abcFAKEfake0123\nPORT=5432\nOTHER_SECRET=defFAKEfake0123\n","x":"keep"}"#,
                &["abcFAKEfake0123", "defFAKEfake0123"][..],
                &[r"\nPORT=5432\n", r#""x":"keep""#][..],
            ),
            (
                r#"{"stdout":"STRIPE_SECRET=abcFAKEfake0123\r\nPORT=5432\r\nOTHER_SECRET=defFAKEfake0123\r\n","x":"keep"}"#,
                &["abcFAKEfake0123", "defFAKEfake0123"][..],
                &[r"\r\nPORT=5432\r\n", r#""x":"keep""#][..],
            ),
            (
                r#"{"stdout":"A_SECRET=xFAKEfake0123\nyyyy\nzz\n","x":"keep"}"#,
                &["xFAKEfake0123"][..],
                &[r"\nyyyy\nzz\n", r#""x":"keep""#][..],
            ),
            (
                r#"{"stdout":"DB_HOST=x\nSTRIPE_SECRET=abcFAKEfake0123\n# comment keep\n","x":"keep"}"#,
                &["abcFAKEfake0123"][..],
                &[r"DB_HOST=x\n", r"\n# comment keep\n", r#""x":"keep""#][..],
            ),
        ] {
            let out = s.scrub(raw);
            assert!(out.contains("[REDACTED:"), "{raw} -> {out}");
            for secret in secrets {
                assert!(!out.contains(secret), "{secret} kept: {raw} -> {out}");
            }
            for survivor in survivors {
                assert!(out.contains(survivor), "{survivor} lost: {raw} -> {out}");
            }
            assert!(
                serde_json::from_str::<serde::de::IgnoredAny>(&out).is_ok(),
                "redaction broke the JSON: {raw} -> {out}"
            );
        }
        // At scale: the lines after the secret keep their size.
        let raw = serde_json::json!({"stdout": format!("A_SECRET=xFAKEfake0123\n{}", "yyyy\nzz\n".repeat(100_000))})
            .to_string();
        let out = s.scrub(&raw);
        assert!(
            !out.contains("xFAKEfake0123") && out.len() > raw.len() - 64,
            "{}",
            out.len()
        );
    }

    /// Outside JSON, a redaction never starts between a backslash and the
    /// character it escapes.
    #[test]
    fn a_redaction_never_starts_inside_an_escape() {
        let s = s();
        let out = s.scrub(r"note: DB_HOST=x\nDB_PASSWORD=hunter2hunter2 done");
        assert!(!out.contains("hunter2"), "{out}");
        assert!(!out.contains(r"x\["), "{out}");
    }

    /// Decoding widens only what the rules see through, never what counts as
    /// a key or a value; a malformed escape is text.
    #[test]
    fn an_escaped_json_tool_result_without_a_secret_is_left_alone() {
        let s = s();
        for raw in [
            r#"{"stdout":"{\"Idempotency-Key\": \"00000000-0000-0000-0000-000000000000\"}\n"}"#,
            r#"{"stdout":"{\"Access-Control-Allow-Credentials\": true}\n"}"#,
            r#"{"stdout":"{\"password_hint\": \"see 1Password\"}\n"}"#,
            r#"{"stdout":"C:\\Users\\me\\token.txt\n"}"#,
            r#"{"stdout":"\ud83d\ude00 \udead \u12 \x41 \"}"#,
        ] {
            assert_eq!(s.scrub(raw), raw, "must be left alone: {raw}");
        }
    }

    /// `Authorization: Basic <base64>` carries `user:password`. The scheme
    /// word sits where the value class expected the secret, so the rule that
    /// names `authorization` never fired; only `Bearer` was caught, and only
    /// because a separate pattern matches the scheme keyword itself.
    #[test]
    fn scrubs_scheme_prefixed_authorization_headers() {
        for raw in [
            "Authorization: Basic YWRtaW46c2VjcmV0cGFzc3dvcmQ=",
            "authorization: Token FAKEfake0123456789",
            "Proxy-Authorization: Digest cmVhbG09ZXhhbXBsZQ==",
        ] {
            let out = s().scrub(raw);
            assert!(
                out.contains("[REDACTED:"),
                "scheme-prefixed credential must be redacted: {raw} -> {out}"
            );
        }
    }

    /// Azure storage connection strings and npm `_authToken` name the secret
    /// without the underscore the generic env rule requires.
    #[test]
    fn scrubs_unprefixed_account_and_auth_token_assignments() {
        for raw in [
            "DefaultEndpointsProtocol=https;AccountName=x;AccountKey=FAKEfake0123456789==;",
            "//registry.npmjs.org/:_authToken=npm_FAKEfake0123456789abcdefghij",
        ] {
            let out = s().scrub(raw);
            assert!(
                out.contains("[REDACTED:"),
                "assignment must be redacted: {raw} -> {out}"
            );
        }
    }

    /// JSON keys and connection strings run the auth word into its `key` or
    /// `token` suffix. The rule needed a hyphen between the two, so the AWS
    /// CLI's credential JSON and Azure connection strings were stored
    /// verbatim.
    #[test]
    fn scrubs_auth_word_names_written_without_a_hyphen() {
        // Fixtures are FAKE shapes, not real values.
        let secret = "FAKEfake0123456789abcdef";
        for input in [
            // `sts assume-role` and `iam create-access-key`, pretty-printed.
            format!(r#"        "SecretAccessKey": "{secret}","#),
            format!(r#"        "SessionToken": "{secret}","#),
            // The `credential_process` JSON `configure export-credentials`
            // prints, and `sso get-role-credentials` in camelCase.
            format!(r#"{{"Version":1,"SecretAccessKey":"{secret}","SessionToken":"{secret}"}}"#),
            format!(r#"{{"secretAccessKey":"{secret}","sessionToken":"{secret}"}}"#),
            // Service Bus / Event Hubs and SignalR connection strings.
            format!(
                "Endpoint=sb://example.servicebus.windows.net/;SharedAccessKeyName=send;\
                 SharedAccessKey={secret}="
            ),
            format!(
                "Endpoint=https://example.service.signalr.net;AccessKey={secret}=;Version=1.0;"
            ),
            // OAuth tokens in a JavaScript client's JSON.
            format!(r#"{{"accessToken":"{secret}","refreshToken":"{secret}"}}"#),
            // Inside a Bash `tool_response` string.
            format!(r#"{{"stdout":"{{\n  \"SecretAccessKey\": \"{secret}\"\n}}\n"}}"#),
        ] {
            let out = s().scrub(&input);
            assert!(!out.contains(secret), "{input} -> {out}");
            assert!(out.contains("[REDACTED:auth_header]"), "{input} -> {out}");
        }
    }

    /// The control: a name with no auth word before the suffix is not a
    /// credential, `SharedAccessKeyName` names the policy rather than the key,
    /// and short values stay under the floor: HTML's keyboard shortcut
    /// attribute, a type annotation, an `await`.
    #[test]
    fn names_without_an_auth_word_before_the_suffix_survive() {
        for keep in [
            // AWS pagination and storage partitioning.
            r#"{"nextToken":"FAKEfake0123456789abcdef"}"#,
            r#""PartitionKey": "tenant-a","#,
            "IdempotencyKey: FAKEfake0123456789abcdef",
            "SharedAccessKeyName=ListenOnly;EntityPath=orders",
            r#"<a href="/" accesskey="s">Home</a>"#,
            "accessToken: string;",
            "const accessToken = await auth.getAccessToken();",
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    /// OAuth client configuration names its secret in camelCase, PascalCase or
    /// kebab-case. The rule took `secret` only before `key` or `token`, and the
    /// env rules need an underscore, so only `client_secret` was redacted.
    #[test]
    fn scrubs_auth_word_secret_names() {
        // Fixtures are FAKE shapes, not real values.
        let secret = "FAKEfake0123456789abcdef";
        let id = "00000000-0000-0000-0000-000000000000";
        for input in [
            // The `AZURE_CREDENTIALS` JSON `azure/login` reads.
            format!(r#"{{"clientId":"{id}","clientSecret":"{secret}","tenantId":"{id}"}}"#),
            // Microsoft.Identity.Web's `appsettings.json`, pretty-printed.
            format!(r#"    "ClientSecret": "{secret}","#),
            // A Spring Boot client registration in YAML and in properties.
            format!("            client-secret: {secret}"),
            format!("spring.security.oauth2.client.registration.github.client-secret={secret}"),
            // The other auth words, in a JavaScript client's JSON.
            format!(r#"{{"consumerSecret":"{secret}","appSecret":"{secret}"}}"#),
            format!(r#"{{"apiSecret":"{secret}"}}"#),
            // Inside a Bash `tool_response` string.
            format!(r#"{{"stdout":"{{\n  \"clientSecret\": \"{secret}\"\n}}\n"}}"#),
        ] {
            let out = s().scrub(&input);
            assert!(!out.contains(secret), "{input} -> {out}");
            assert!(out.contains("[REDACTED:auth_header]"), "{input} -> {out}");
        }
    }

    /// The control: alone, `secret` names a Kubernetes Secret rather than
    /// holding one, a Helm chart's `existingSecret` takes a Secret's name, and
    /// a type annotation or an unexpanded placeholder carries no value.
    #[test]
    fn secret_names_without_an_auth_word_survive() {
        for keep in [
            "      secret:\n        secretName: tls-certificates",
            "  existingSecret: my-release-postgresql",
            "  clientSecret: string;",
            r#"  "clientSecret": "${CLIENT_SECRET}","#,
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    /// Python prints a dict, and `console.log` an object, with its strings in
    /// single quotes. The rule took only double quotes around a key or value,
    /// so a credential printed that way matched no pattern and was stored as
    /// written.
    #[test]
    fn scrubs_single_quoted_auth_values() {
        // Fixtures are FAKE shapes, not real values.
        let secret = "FAKEfake0123456789abcdef";
        for input in [
            // A Python dict as `print` writes it.
            format!("{{'user': 'admin', 'password': '{secret}'}}"),
            // A Node object as `console.log` writes it.
            format!("{{ user: 'admin', password: '{secret}', port: 5432 }}"),
            format!("{{ apiKey: '{secret}', accessToken: '{secret}' }}"),
            // Python keyword arguments and Django's `DATABASES`.
            format!("psycopg2.connect(host='db', password='{secret}')"),
            format!("        'PASSWORD': '{secret}',"),
            // Single-quoted YAML and shell.
            format!("password: '{secret}'"),
            format!("export PASSWORD='{secret}'"),
            // A scheme inside the quotes.
            format!("headers: {{ Authorization: 'Basic {secret}' }}"),
        ] {
            let out = s().scrub(&input);
            assert!(!out.contains(secret), "{input} -> {out}");
            assert!(out.contains("[REDACTED:auth_header]"), "{input} -> {out}");
        }
        // The value ends at its closing quote, so the rest of the dict stays.
        let dict = format!("{{'user': 'admin', 'password': '{secret}', 'port': 5432}}");
        assert_eq!(
            s().scrub(&dict),
            "{'user': 'admin', '[REDACTED:auth_header]', 'port': 5432}"
        );
        // A lone Tier-2 marker keeps its specific label, as in double quotes.
        assert_eq!(
            s().scrub("{ apiKey: 'sk-leak-0123456789abcdef0123' }"),
            "{ apiKey: '[REDACTED:api_key]' }"
        );
    }

    /// The control: a value under the floor, an auth word that is the value
    /// or only part of a longer name, and an apostrophe in prose stay as
    /// written.
    #[test]
    fn single_quoted_values_without_a_secret_survive() {
        for keep in [
            "fetch(url, { credentials: 'include' })",
            "{ password: '' }",
            "{ type: 'password', name: 'password', autocomplete: 'current-password' }",
            "input[type='password']",
            "passwordHint: 'Use 8 or more characters'",
            "the user's password isn't 'hunter2'",
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    /// Quoted credentials containing symbols such as `@`, `#`, `$`, `!` and `;`
    /// were skipped when a symbol fell inside the first 8 characters (or 32
    /// for bare `token`), and truncated at the symbol with the tail left in
    /// clear when it fell later.
    #[test]
    fn scrubs_quoted_auth_and_token_values_with_symbols() {
        // Low-entropy fake fixtures so gitleaks sees no credential-shaped literal.
        let check = |input: &str, leaked: &[&str], expected: &str| {
            let out = s().scrub(input);
            assert_eq!(out, expected, "{input} -> {out}");
            for part in leaked {
                assert!(!out.contains(part), "{part} leaked: {input} -> {out}");
            }
            if input.starts_with(r#"{"stdout":"#) {
                assert!(
                    serde_json::from_str::<serde::de::IgnoredAny>(&out).is_ok(),
                    "invalid JSON: {out}"
                );
            }
        };

        check(
            r#"{"password":"p@ssw0rd!","host":"db"}"#,
            &["p@ssw0rd!"],
            r#"{"[REDACTED:auth_header]","host":"db"}"#,
        );
        check(
            "{'user': 'admin', 'password': 'k#9Lm$2q', 'port': 5432}",
            &["k#9Lm$2q"],
            "{'user': 'admin', '[REDACTED:auth_header]', 'port': 5432}",
        );
        check(
            r#"{"password":"11112222!rest","host":"db"}"#,
            &["11112222", "!rest"],
            r#"{"[REDACTED:auth_header]","host":"db"}"#,
        );
        check(
            r#"{"clientSecret":"k#9Lm$2q","tenant":"common"}"#,
            &["k#9Lm$2q"],
            r#"{"[REDACTED:auth_header]","tenant":"common"}"#,
        );
        check(
            r#"{"password" => "p@ssw0rd!", "host" => "db"}"#,
            &["p@ssw0rd!"],
            r#"{"[REDACTED:auth_header]", "host" => "db"}"#,
        );
        check(
            r#"{"Authorization":"Basic p@ssw0rd!","ok":true}"#,
            &["p@ssw0rd!"],
            r#"{"[REDACTED:auth_header]","ok":true}"#,
        );
        check(
            r#"{"stdout":"{\"password\":\"11112222!rest\",\"host\":\"db\"}\n","stderr":""}"#,
            &["11112222", "!rest"],
            r#"{"stdout":"{\"[REDACTED:auth_header]\",\"host\":\"db\"}\n","stderr":""}"#,
        );
        check(
            r#"{"token":"00001111!22223333000011112222333","ok":true}"#,
            &["00001111!22223333000011112222333"],
            r#"{"[REDACTED:auth_header]","ok":true}"#,
        );
        check(
            "{'token': '00001111!22223333000011112222333', 'ok': true}",
            &["00001111!22223333000011112222333"],
            "{'[REDACTED:auth_header]', 'ok': true}",
        );
        check(
            r#"{"token":"00001111222233330000111122223333!rest","ok":true}"#,
            &["0000111122223333", "!rest"],
            r#"{"[REDACTED:auth_header]","ok":true}"#,
        );
        let head = "tid=aaa";
        let mid = "proxy-ep=https://a.test";
        let tail = "exp=1:aaa";
        check(
            &format!(r#"let token = "{head};{mid};{tail}";"#),
            &[head, tail],
            r#"let [REDACTED:auth_header]";"#,
        );
        check(
            r#"{"apiKey":"prefix!sk-leak-0123456789abcdef0123"}"#,
            &["prefix!", "0123456789"],
            r#"{"[REDACTED:auth_header]"}"#,
        );
        check(
            r#"{"apiKey":"sk-leak-0123456789abcdef0123!tail"}"#,
            &["0123456789", "!tail"],
            r#"{"[REDACTED:auth_header]"}"#,
        );
        check(
            "{'apiKey': 'sk-leak-0123456789abcdef0123!tail'}",
            &["0123456789", "!tail"],
            "{'[REDACTED:auth_header]'}",
        );
    }

    /// Brackets, braces, whitespace and short strings keep template
    /// placeholders, lone Tier-2 markers and prose untouched even with symbols.
    #[test]
    fn quoted_values_with_symbols_preserve_placeholders_and_prose() {
        for keep in [
            r#"{"clientSecret": "${CLIENT_SECRET}"}"#,
            r#"{"password": "{{DB_PASSWORD}}"}"#,
            r#"{"password": "[redacted]"}"#,
            r#"{"apiKey": "[REDACTED:api_key]"}"#,
            r#"{"token": "[REDACTED:gitlab_token]"}"#,
            r#"{"token": "short!12"}"#,
            "credentials: (optional)",
            "Authorization: <token>",
        ] {
            assert_eq!(s().scrub(keep), keep);
        }
    }

    /// The `.netrc` rules repeat a multi-line gap between tokens and the
    /// `_auth` rule scans a base64 run for an encoded `:`, so entries that
    /// never reach a password and long base64 runs without a `:` are their
    /// worst case. An 8x larger input may cost at most 32x the time.
    #[test]
    fn netrc_and_auth_rules_stay_linear_on_hostile_input() {
        let sanitizer = s();
        type Shape = fn(usize) -> String;
        let shapes: [(&str, Shape); 9] = [
            ("entries without a password", |n| {
                "machine a.example login c account d ".repeat(n / 36)
            }),
            ("hosts with comment gaps", |n| {
                "machine a.example\n  # c\n".repeat(n / 23)
            }),
            ("numbered gaps", |n| {
                "machine a.b\n 12\t login ".repeat(n / 24)
            }),
            ("letter-only passwords", |n| {
                "default login c password word ".repeat(n / 30)
            }),
            ("edited entries without a new password", |n| {
                format!(
                    "machine a.b login c password x\n{}",
                    "+ password\n".repeat(n / 12)
                )
            }),
            ("unclosed quoted password", |n| {
                format!("machine a.b login c password \"{}", "a ".repeat(n / 2))
            }),
            ("auth keys without a value", |n| {
                "_auth=\"auth\":".repeat(n / 13)
            }),
            ("long base64 without a colon", |n| {
                format!("\"auth\": \"{}", "QUFB".repeat(n / 4))
            }),
            ("repeated short base64", |n| "_auth=QUFB ".repeat(n / 11)),
        ];
        let fastest = |input: &str| {
            (0..3)
                .map(|_| {
                    let started = std::time::Instant::now();
                    let _ = sanitizer.scrub(input);
                    started.elapsed()
                })
                .min()
                .unwrap()
        };
        for (name, shape) in shapes {
            let small_time = fastest(&shape(32 * 1024));
            let large_time = fastest(&shape(256 * 1024));
            assert!(
                large_time < small_time * 32 + std::time::Duration::from_millis(50),
                "{name}: 32 KiB took {small_time:?}, 256 KiB took {large_time:?}"
            );
        }
    }

    /// The quoted rules scan a value up to its closing quote, so input full of
    /// opened quotes that never close, or of keys whose values stop short of
    /// the floor, is the worst case for them. The scrub must stay linear in
    /// the input: an 8x larger input may cost at most 32x the time, well
    /// short of the 64x a quadratic scan would need, and the hostile inputs
    /// keep their bytes or lose only the secret.
    #[test]
    fn quoted_value_rules_stay_linear_on_hostile_input() {
        let sanitizer = s();
        type Shape = fn(usize) -> String;
        let shapes: [(&str, Shape); 16] = [
            ("unclosed spaced password", |n| {
                format!("{{\"password\":\"a {}", "b ".repeat(n / 2))
            }),
            ("connection keys without a value", |n| ";pwd=".repeat(n / 5)),
            ("unclosed double quote", |n| {
                format!("{{\"password\":\"{}", "a!".repeat(n / 2))
            }),
            ("unclosed single quote", |n| {
                format!("{{'password': '{}", "a!".repeat(n / 2))
            }),
            ("keys under the floor", |n| {
                "\"password\":\"a!".repeat(n / 14)
            }),
            ("bare token keys", |n| " token:'ab!".repeat(n / 11)),
            ("escaped quotes", |n| {
                format!("password:\\\\\\\"{}", "\\".repeat(n))
            }),
            ("env joined quotes", |n| {
                format!("DB_PASSWORD='{}", r"a'\''".repeat(n / 5))
            }),
            ("env glued quotes", |n| {
                format!("DB_PASSWORD='a{}", "'x".repeat(n / 2))
            }),
            ("env unclosed keys", |n| "DB_PASSWORD='a!\n".repeat(n / 16)),
            ("curl without a password", |n| "curl -u a ".repeat(n / 10)),
            ("curl unclosed quote", |n| {
                format!("curl -u \"a:b{}", "c ".repeat(n / 2))
            }),
            ("password flags without a value", |n| {
                "--password a ".repeat(n / 13)
            }),
            ("password flag before a long word", |n| {
                format!("--password {}", "a".repeat(n))
            }),
            ("userless URL without a host", |n| "a://:b".repeat(n / 6)),
            ("many secrets", |n| {
                "{\"password\":\"p@ss0000w0rd!\"}".repeat(n / 28)
            }),
        ];
        let fastest = |input: &str| {
            (0..3)
                .map(|_| {
                    let started = std::time::Instant::now();
                    let out = sanitizer.scrub(input);
                    (started.elapsed(), out)
                })
                .min_by_key(|(elapsed, _)| *elapsed)
                .unwrap()
        };
        for (name, shape) in shapes {
            let small = shape(32 * 1024);
            let large = shape(256 * 1024);
            let (small_time, _) = fastest(&small);
            let (large_time, out) = fastest(&large);
            assert!(
                large_time < small_time * 32 + std::time::Duration::from_millis(50),
                "{name}: 32 KiB took {small_time:?}, 256 KiB took {large_time:?}"
            );
            if name == "many secrets" {
                assert!(!out.contains("p@ss0000w0rd!"), "{name} leaked");
                assert!(out.contains("[REDACTED:auth_header]"), "{name}");
            } else if name.starts_with("env") {
                assert!(out.contains("[REDACTED:env_secret]"), "{name}");
            } else {
                assert_eq!(out, large, "{name} must stay byte-identical");
            }
        }
    }

    /// Page bodies and observations are replayed to a terminal by
    /// `ai-memory read-page` / `search`, and a NUL makes the markdown file
    /// binary, so `grep` skips it and git stops diffing it.
    #[test]
    fn strips_terminal_control_sequences_and_nul() {
        let out = s().scrub(
            "red \u{1b}[31mtext\u{1b}[0m title \u{1b}]0;pwned\u{7}\
             bidi \u{202e}reversed\u{202c} nul \u{0}end\n\ttabbed",
        );
        for bad in ['\u{1b}', '\u{7}', '\u{0}', '\u{202e}', '\u{202c}'] {
            assert!(
                !out.contains(bad),
                "{bad:?} must not survive into a page or a terminal: {out:?}"
            );
        }
        assert!(
            !out.contains("[31m") && !out.contains("]0;"),
            "the sequence bodies must go with their escapes: {out:?}"
        );
        assert!(
            out.contains("red text title ") && out.ends_with("end\n\ttabbed"),
            "text, newlines and tabs must survive: {out:?}"
        );
    }

    /// The value floor is what keeps ordinary `key: value` prose intact; the
    /// new quote and scheme allowances must not erode it.
    #[test]
    fn keeps_short_and_non_secret_values() {
        for raw in [
            "Access-Control-Allow-Credentials: true",
            "Idempotency-Key: abc",
            "note: the password is stored in 1Password",
        ] {
            let out = s().scrub(raw);
            assert_eq!(out, raw, "must be left alone: {raw}");
        }
    }

    /// ai-memory's own credentials: the root bearer `generate-auth-token`
    /// mints (64 hex characters) under the bare `token` key a hook spool
    /// entry stores it in, and the `aim_`/`ams_` keys and session secrets.
    /// An agent printing a spool entry while debugging delivery is how the
    /// first reaches a tool result (#1982). The rest of the result is kept
    /// and still parses.
    #[test]
    fn ai_memorys_own_credentials_are_redacted() {
        // Fixtures are FAKE shapes, not real values.
        let s = s();
        let hex = "0123456789abcdef".repeat(4);
        let key = format!("aim_{}", "FAKEfake0123-_xy".repeat(3));
        let session = format!("ams_{}", "FAKEfake0123-_xy".repeat(3));
        let spool = format!(
            r#"{{"stdout":"{{\"url\":\"http://127.0.0.1:0/hook?event=post-tool-use\",\"body\":\"...\",\"created_ms\":0,\"auth_mode\":\"static\",\"token\":\"{hex}\",\"attempts\":0}}\n","stderr":"","interrupted":false}}"#
        );
        let out = s.scrub(&spool);
        assert!(!out.contains(&hex), "{spool} -> {out}");
        let parsed: serde_json::Value = serde_json::from_str(&out)
            .unwrap_or_else(|e| panic!("redaction broke the JSON ({e}): {out}"));
        let inner = parsed["stdout"].as_str().unwrap();
        assert!(
            inner.contains(r#""auth_mode":"static""#) && inner.contains(r#""attempts":0}"#),
            "the fields around the token must survive: {out}"
        );
        assert_eq!(parsed["interrupted"], false, "{out}");

        for (raw, secret) in [
            (format!(r#"{{"token":"{hex}"}}"#), hex.as_str()),
            (
                format!(r#"{{"stdout":"{{\\\"token\\\":\\\"{hex}\\\"}}"}}"#),
                hex.as_str(),
            ),
            (format!("token = \"{hex}\"\n"), hex.as_str()),
            (format!("token: '{hex}'\n"), hex.as_str()),
            (format!("TOKEN={hex}"), hex.as_str()),
            (format!(r#"{{"token":"{key}","id":"k1"}}"#), key.as_str()),
            (format!("$ cat hook-key\n{key}\n"), key.as_str()),
            (
                format!("Cookie: ai_memory_session={session}"),
                session.as_str(),
            ),
        ] {
            let out = s.scrub(&raw);
            assert!(
                out.contains("[REDACTED:") && !out.contains(secret),
                "credential must be redacted: {raw} -> {out}"
            );
        }
    }

    /// The bare `token` key also names tokenizer output, counts and short
    /// literals, and `aim_` starts ordinary identifiers; none of those carry
    /// a credential, so the value floor and the key-prefix shape leave them
    /// byte-identical.
    #[test]
    fn a_bare_token_key_without_a_credential_is_left_alone() {
        let s = s();
        for raw in [
            r#"{"token":"Hello","logprob":-0.12}"#,
            r#"{"tokens":1234,"token_count":1234567890}"#,
            r#"{"stdout":"{\"token\":\"short-lived\"}\n"}"#,
            "token: the next word the model emits",
            "Continuation-Token: 0123456789abcdef0123456789abcdef0123456789",
            "let aim_target_position = aim_offset + 1;",
            "ams_ and aim_ are the key prefixes",
        ] {
            assert_eq!(s.scrub(raw), raw, "must be left alone: {raw}");
        }
    }

    /// `strip_control` runs before matching, so a word glued onto a key by a
    /// stripped character used to leave the key whole: the `aim_`/`ams_` rule
    /// and the AWS rule both required a left word boundary that the removal
    /// had just destroyed, and `amk_` had no rule at all (GHSA-6pmr-q79m-87vp,
    /// item 5). The own-prefix rule is now left-unanchored; the AWS rule
    /// additionally accepts a percent-encoded byte.
    #[test]
    fn a_key_glued_onto_a_word_by_a_stripped_character_is_still_redacted() {
        let s = s();
        let tail = "FAKEfake0123-_xy".repeat(3); // 48 base64url chars, > the 40 floor
        for prefix in ["aim_", "ams_", "amk_"] {
            let key = format!("{prefix}{tail}");
            for glued in [
                format!("title\u{7}{key}"),      // a removed BEL
                format!("title\u{1b}[32m{key}"), // a removed ANSI colour code
                format!("word%20{key}"),         // a percent-encoded byte
                format!("prefixword{key}"),      // a letter directly before it
            ] {
                let out = s.scrub(&glued);
                assert!(
                    out.contains("[REDACTED:ai_memory_key]") && !out.contains(&tail),
                    "glued key must be redacted: {glued:?} -> {out:?}"
                );
            }
        }
        // AWS: the percent-encoded byte and boundary cases still work (an
        // ordinary adjacent letter without a stripped control character stays
        // unmatched on purpose — redacting `AKIA` mid-word would destroy
        // uppercase text).
        for aws in [
            "url?k=%20AKIAFAKEFAKEFAKEFAKE",
            "set AKIAFAKEFAKEFAKEFAKE here",
        ] {
            let out = s.scrub(aws);
            assert!(
                out.contains("[REDACTED:aws_key]") && !out.contains("FAKEFAKE"),
                "AWS key must be redacted: {aws:?} -> {out:?}"
            );
        }
    }

    /// Overlapping Tier-2 credential rules must merge their spans before
    /// rewriting so an inner match never injects `[` into a surrounding
    /// credential and leaves prefix/suffix bytes in clear (GHSA-m7mm-crc8-ffcq).
    #[test]
    fn overlapping_credential_rules_redact_the_entire_outer_credential() {
        assert_eq!(BUILTIN_PATTERNS[PRIVATE_KEY_TIER_END].1, "bearer_token");
        assert_eq!(
            BUILTIN_PATTERNS[CREDENTIAL_TIER_END - 1].1,
            "url_credentials"
        );
        assert_eq!(BUILTIN_PATTERNS[CREDENTIAL_TIER_END].1, "password");

        let s = s();
        let z19 = "Z".repeat(19);
        let a20 = "A".repeat(20);
        let z42 = "Z".repeat(42);

        // 1. `sk-…` embedded inside an `aim_…` key: previously `api_key`
        // rewrote `sk-…` first, injecting `[` and leaving `aim_<19×Z>_` clear.
        let aim_with_sk = format!("wordaim_{z19}_sk-{a20}");
        let out = s.scrub(&aim_with_sk);
        assert_eq!(out, "word[REDACTED:api_key]");
        assert!(!out.contains(&z19) && !out.contains(&a20) && !out.contains("aim_"));
        assert_eq!(s.scrub(&out), out);

        // 2. `aim_…` inside a `Bearer` token with a `.YYYYYYY` suffix:
        // previously `ai_memory_key` stopped at `.` if it won or split the
        // outer bearer; merged spans keep the full bearer redaction.
        let bearer_aim = format!("Authorization: Bearer aim_{z42}A.YYYYYYY");
        let out = s.scrub(&bearer_aim);
        assert_eq!(out, "Authorization: [REDACTED:bearer_token]");
        assert!(!out.contains(&z42) && !out.contains("YYYYYYY") && !out.contains("aim_"));
        assert_eq!(s.scrub(&out), out);

        // 3. `sk-…` embedded inside a JWT and inside a dotless base64 JSON token:
        // previously `api_key` ran before `jwt`/`base64_json_token` and left
        // the outer header/payload/signature fragments in clear.
        let jwt_overlap = format!(
            "eyJ{}_sk-{}.{}.{}",
            "A".repeat(17),
            "B".repeat(20),
            "C".repeat(16),
            "D".repeat(16)
        );
        let out = s.scrub(&jwt_overlap);
        assert_eq!(out, "[REDACTED:api_key]");
        assert!(
            !out.contains("eyJ")
                && !out.contains(&"C".repeat(16))
                && !out.contains(&"D".repeat(16))
        );
        assert_eq!(s.scrub(&out), out);

        let b64_overlap = format!(
            "eyJ{}_sk-{}{}=",
            "A".repeat(20),
            "B".repeat(20),
            "C".repeat(10)
        );
        let out = s.scrub(&b64_overlap);
        assert_eq!(out, "[REDACTED:api_key]");
        assert!(!out.contains("eyJ") && !out.contains(&"C".repeat(10)));
        assert_eq!(s.scrub(&out), out);

        // 4. JSON string escaping both an invisible boundary (`\u200b`) and a
        // prefix letter (`\u0069`): dropping `\u200b` in the single fused view
        // caused the first `Bearer` to swallow the second `Bearer` while the
        // plain pass stopped at `\`. Test both 8-char and 10-char first tokens
        // (10 + 6 = 16 hits `bearer_token`'s 16-char floor in `fused`).
        for first_tok in ["ABCDEFGH", "ABCDEFGHIJ"] {
            let escaped = format!(r#""Bearer {first_tok}\u200bBearer a\u0069m_{z42}A=YYYYYYY""#);
            let out = s.scrub(&escaped);
            assert!(
                !out.contains(&z42) && !out.contains("YYYYYYY") && !out.contains(r"a\u0069m_"),
                "{escaped} -> {out}"
            );
            assert!(
                serde_json::from_str::<serde_json::Value>(&out).is_ok(),
                "redaction must preserve valid JSON: {out}"
            );
            assert_eq!(s.scrub(&out), out);
        }

        // 5. Tier-2 × Tier-3 composite suffix/prefix on `auth_header` and bare
        // `token`: when Tier 2 redacts an inner credential (`aim_…`) inside a
        // header or `token:` value that carries an unredacted prefix or suffix
        // (`.YYYYYYY`), Tier 3 redacts the entire outer value so no tail fragment
        // survives in clear.
        for composite in [
            format!("X-Api-Key: aim_{z42}A.YYYYYYY"),
            format!("X-Api-Key: prefix1234_aim_{z42}A.YYYYYYY"),
            format!("token: aim_{z42}A.YYYYYYY"),
            format!("token = \"prefix_aim_{z42}A.YYYYYYY\""),
        ] {
            let out = s.scrub(&composite);
            assert!(
                out.contains("[REDACTED:auth_header]")
                    && !out.contains(&z42)
                    && !out.contains("YYYYYYY")
                    && !out.contains("prefix"),
                "{composite} -> {out}"
            );
            assert_eq!(s.scrub(&out), out);
        }
        let escaped_composite = format!(
            r#"{{"stdout":"{{\"token\":\"aim_{z42}A.YYYYYYY\",\"attempts\":0}}\n","interrupted":false}}"#
        );
        let out = s.scrub(&escaped_composite);
        assert!(
            out.contains("[REDACTED:auth_header]")
                && !out.contains(&z42)
                && !out.contains("YYYYYYY")
                && out.contains(r#"\"attempts\":0"#),
            "{escaped_composite} -> {out}"
        );
        assert!(serde_json::from_str::<serde_json::Value>(&out).is_ok());
        assert_eq!(s.scrub(&out), out);

        // 6. Controls: `auth_header` and bare `token` stay in Tier 3 so a single
        // cleanly redacted Tier-2 marker keeps its header/key name and specific
        // label, and benign `wordaim_short` stays unchanged.
        assert_eq!(
            s.scrub("X-Api-Key: Bearer FAKEfakeFAKEfake0123456789"),
            "X-Api-Key: [REDACTED:bearer_token]"
        );
        let glpat = format!("{}-{}", "glpat", "FAKEfake0123456789ab");
        assert_eq!(
            s.scrub(&format!("Private-Token: {glpat}")),
            "Private-Token: [REDACTED:gitlab_token]"
        );
        assert_eq!(
            s.scrub(&format!("token: {glpat}")),
            "token: [REDACTED:gitlab_token]"
        );
        assert_eq!(s.scrub("wordaim_short"), "wordaim_short");
    }

    #[test]
    fn scrub_json_redacts_key_dependent_secrets_and_keeps_shape() {
        let s = Sanitizer::builtin();
        let input = serde_json::json!({
            "password": "hunter2hunter2",
            "nested": [{ "api_key": "abcdefgh12345678", "db_password": "correct-horse-battery" }],
            "note": "hello world",
            "count": 3,
            "flag": true,
            "short": { "token": "abc" },
            "inline": "password=hunter2hunter2",
        });
        let out = s.scrub_json(input);
        let text = out.to_string();
        for secret in [
            "hunter2hunter2",
            "abcdefgh12345678",
            "correct-horse-battery",
        ] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert!(
            out["password"]
                .as_str()
                .is_some_and(|v| v.starts_with("[REDACTED:"))
        );
        assert!(
            out["nested"][0]["api_key"]
                .as_str()
                .is_some_and(|v| v.starts_with("[REDACTED:"))
        );
        // Controls: keys, ordinary text and non-string values survive.
        assert_eq!(out["note"], "hello world");
        assert_eq!(out["count"], 3);
        assert_eq!(out["flag"], true);
        assert_eq!(out["short"]["token"], "abc");
        assert!(out["nested"][0].get("db_password").is_some());
    }

    /// The #3279 key-dependent rules reach a JSON value through its pair, and
    /// every other entry keeps its value.
    #[test]
    fn scrub_json_applies_the_password_and_assignment_rules() {
        let s = Sanitizer::builtin();
        let out = s.scrub_json(serde_json::json!({
            "password": "hunt3r",
            "passphrase": "open sesame",
            "DB_PASS": "FAKEfake0123",
            "SECRET": "FAKEfake4567",
            "pwd": "/home/u",
            "note": "keep this text",
        }));
        for key in ["password", "passphrase", "DB_PASS", "SECRET"] {
            assert!(
                out[key]
                    .as_str()
                    .is_some_and(|v| v.starts_with("[REDACTED:")),
                "{key}: {out}"
            );
        }
        assert_eq!(out["pwd"], "/home/u");
        assert_eq!(out["note"], "keep this text");
    }

    #[test]
    fn scrub_json_redacts_the_rest_of_a_partly_redacted_value() {
        let s = Sanitizer::builtin();
        let mixed = concat!("hunter2-", "sk-FAKEfake0123456789abcdef");
        for key in ["password", "db_password"] {
            let out = s.scrub_json(serde_json::json!({ key: mixed }));
            let value = out[key].as_str().unwrap();
            assert!(!value.contains("hunter2"), "{key}: {value}");
            assert!(value.starts_with("[REDACTED:"), "{key}: {value}");
        }
    }

    #[test]
    fn scrub_json_leaves_empty_values_empty() {
        let s = Sanitizer::builtin();
        let input = serde_json::json!({ "password": "", "db_password": "" });
        assert_eq!(s.scrub_json(input.clone()), input);
    }

    #[test]
    fn scrub_json_keeps_every_value_when_scrubbed_keys_collide() {
        let s = Sanitizer::builtin();
        let first = concat!("ghp_", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let second = concat!("ghp_", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        let out = s.scrub_json(serde_json::json!({ first: "one", second: "two" }));
        assert_eq!(
            out,
            serde_json::json!({
                "[REDACTED:github_token]": "one",
                "[REDACTED:github_token]#2": "two",
            })
        );
    }

    #[test]
    fn scrub_json_scrubs_object_keys() {
        let s = Sanitizer::builtin();
        let key = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let out = s.scrub_json(serde_json::json!({ key: "plain value" }));
        let text = out.to_string();
        assert!(!text.contains(key), "{text}");
        // The key's own secret must not mark an innocent value.
        assert!(text.contains("plain value"), "{text}");
    }

    /// Page paths (#3279): a credential in a name is refused, a name that
    /// only resembles one is not. Each control was refused while the check
    /// diffed `scrub` output.
    #[test]
    fn a_page_path_carries_a_credential_only_at_a_token_boundary() {
        let s = Sanitizer::builtin();
        let own_key = concat!("aim_", "FAKEfake0123456789FAKEfake0123456789FAKEf");
        let github = format!("ghp_{}", "c4n4ry".repeat(6));
        let aws = concat!("AKIA", "FAKEFAKE01234567");
        for leaky in [
            format!("notes/{own_key}.md"),
            format!("notes/{github}.md"),
            format!("notes/key-{aws}.md"),
            format!("notes/x.{own_key}.md"),
            format!("x/MY_TOKEN={}.md", "abcdef123456"),
            format!("{own_key}/notes.md"),
            // A mid-word match must not hide a real key later in the word.
            format!("notes/teams_{own_key}.md"),
            format!("notes/claim_{own_key}.md"),
            format!("notes/params_for_{own_key}.md"),
            // A character the strip removes still separates the key.
            format!("notes/x\u{202C}{own_key}.md"),
            format!("notes/x\u{85}{own_key}.md"),
            format!("notes/x\u{200B}{own_key}.md"),
            // Rules with their own left anchor keep it.
            format!("notes/key%3D{aws}.md"),
            format!("notes/q%3D{}.md", concat!("sk-", "proj-FAKEfake01234567")),
            format!("notes/v2{}.md", concat!("sk-", "FAKEfake0123456789ab")),
        ] {
            assert!(s.path_carries_credential(&leaky), "{leaky}");
        }
        for name in [
            "decisions/claim_handoff_before_starting_work_in_parallel_sessions.md",
            "gotchas/teams_should_use_separate_workspaces_per_client.md",
            "notes/streams_merge_order_for_observation_and_vector_rrf.md",
            "notes/Claim_Handoff_Before_Starting_Work_In_Parallel_Sessions_Now.md",
            "notes/sk-learn-pipeline-tuning.md",
            "ops/.aws-setup.md",
            "dotfiles/.ssh/config.md",
            "notes/.kube/contexts.md",
        ] {
            assert!(!s.path_carries_credential(name), "{name}");
        }
        // Text keeps every rule as it was: the same names still redact there.
        assert_ne!(
            s.scrub("claim_handoff_before_starting_work_in_parallel_sessions"),
            "claim_handoff_before_starting_work_in_parallel_sessions"
        );
        assert_ne!(s.scrub("/.ssh/config"), "/.ssh/config");
        // The configured allowlist and extra patterns apply to paths too.
        let custom = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![r"PROJ-[0-9]{6}".into()],
            allowlist: vec!["c4n4ry".into()],
        })
        .unwrap();
        assert!(custom.path_carries_credential("notes/PROJ-123456.md"));
        assert!(!custom.path_carries_credential(&format!("notes/{github}.md")));
    }

    /// Issue #3304 item 1: removing a control character or ANSI escape between
    /// a word and a key must still leave a matching boundary for anchored
    /// rules, without reopening split-secret bypasses.
    #[test]
    fn stripped_control_character_acts_as_a_matching_boundary() {
        let s = Sanitizer::builtin();
        let sk = concat!("sk-", "FAKEfake0123456789ab");
        let aws = concat!("AKIA", "FAKEFAKE01234567");
        let hf = concat!("hf_", "FAKEfake0123456789abcdef012345");
        let stripe_live = concat!("sk_live_", "FAKEfake0123456789");
        let stripe_test = concat!("sk_test_", "FAKEfake0123456789");
        let sendgrid = concat!(
            "SG.",
            "FAKEfake01234567",
            ".",
            "FAKEfake0123456789abcdef0123456789"
        );
        let vault = concat!("hvs.", "FAKEfake0123456789abcdef0123");
        let databricks = format!("dapi{}", "01234567".repeat(4));
        let hex32 = "0123456789abcdef0123456789abcdef";
        let tg = concat!("123456789:", "AAFAKEfake0123456789abcdef012345678");

        for (input, secret, expected) in [
            (format!("word\u{202c}{sk}"), sk, "word[REDACTED:api_key]"),
            (format!("word\x1b[31m{aws}"), aws, "word[REDACTED:aws_key]"),
            (format!("{aws}\x1b[0mword"), aws, "[REDACTED:aws_key]word"),
            (
                "word\u{85}DB_PASS=hunter22".into(),
                "hunter22",
                "word[REDACTED:env_secret]",
            ),
            (
                "word\u{202c}SMTP_PWD=hunter22".into(),
                "hunter22",
                "word[REDACTED:env_secret]",
            ),
            (
                "word\u{0}SECRET=hunter22".into(),
                "hunter22",
                "word[REDACTED:env_secret]",
            ),
            (
                format!("word\u{202c}{hf}"),
                hf,
                "word[REDACTED:huggingface_token]",
            ),
            (
                format!("word\u{7}{stripe_live}"),
                stripe_live,
                "word[REDACTED:stripe_key]",
            ),
            (
                format!("word\u{7}{stripe_test}"),
                stripe_test,
                "word[REDACTED:stripe_key]",
            ),
            (
                format!("word\u{202e}{sendgrid}"),
                sendgrid,
                "word[REDACTED:sendgrid_key]",
            ),
            (
                format!("word\u{7}{vault}"),
                vault,
                "word[REDACTED:vault_token]",
            ),
            (
                format!("word\u{7}{databricks}"),
                databricks.as_str(),
                "word[REDACTED:databricks_token]",
            ),
            (
                format!("word\u{202c}token={hex32}"),
                hex32,
                "word[REDACTED:auth_header]",
            ),
            (
                "word\u{202c}MY_KEY_ID=fake0000fake0000".into(),
                "fake0000fake0000",
                "word[REDACTED:env_secret]",
            ),
            (
                format!("word\u{202c}{tg}\x1b[0mTAIL"),
                tg,
                "word[REDACTED:telegram_token]",
            ),
            (
                "word\u{202c}123456:ABC-DEF1234ghIkl-zyx57W2v1u123ew11\x1b[0mword".into(),
                "ABC-DEF1234ghIkl-zyx57W2v1u123ew11",
                "word[REDACTED:telegram_token]word",
            ),
            // Stripped character before a key AND another stripped character
            // inside the same key must neither bypass nor leak the tail.
            (
                concat!("word\x1b[31msk-", "\x1b[0mFAKEfake0123456789ab").into(),
                "FAKEfake0123456789ab",
                "word[REDACTED:api_key]",
            ),
            (
                concat!("word\x1b[31msk-", "FAKEfake0123456789\x1b[0mSECRET_TAIL").into(),
                "SECRET_TAIL",
                "word[REDACTED:api_key]",
            ),
            (
                "word\x1b[31mAKIA\x1b[0mFAKEFAKE01234567".into(),
                "FAKEFAKE01234567",
                "word[REDACTED:aws_key]",
            ),
            (
                "word\x1b[31mAKIA\x1b[0mFAKEFAKE01234567\x1b[0mword".into(),
                "FAKEFAKE01234567",
                "word[REDACTED:aws_key]word",
            ),
            (
                "word\x1b[31mDB_\x1b[0mPASS=hunter22".into(),
                "hunter22",
                "word[REDACTED:env_secret]",
            ),
            (
                "word\x1b[31mtoken=0123456789abcdef\x1b[0m0123456789abcdef".into(),
                "0123456789abcdef",
                "word[REDACTED:auth_header]",
            ),
            (
                "FOO\x1b[31mSECRET=hunter22".into(),
                "hunter22",
                "FOO[REDACTED:env_secret]",
            ),
            (
                "中文\x1b[31mpassword=\"hunter22\"".into(),
                "hunter22",
                "中文[REDACTED:auth_header]\"",
            ),
            (
                "中文\x1b[31mMY_KEY=hunter22".into(),
                "hunter22",
                "中文[REDACTED:env_secret]",
            ),
            (
                "123\x1b[31mMY_KEY=hunter22".into(),
                "hunter22",
                "123[REDACTED:env_secret]",
            ),
            (
                "2026\x1b[31mDB_SECRET=hunter22".into(),
                "hunter22",
                "2026[REDACTED:env_secret]",
            ),
            (
                "_foo\x1b[31mMY_TOKEN=hunter22".into(),
                "hunter22",
                "_foo[REDACTED:env_secret]",
            ),
            (
                "word\x1b[31m--password hunter22".into(),
                "hunter22",
                "word--password [REDACTED:cli_password]",
            ),
            (
                "cmd\u{b}--password hunter22".into(),
                "hunter22",
                "cmd--password [REDACTED:cli_password]",
            ),
            (
                "password=\"hunt3r\"\x1b[0mword".into(),
                "hunt3r",
                "password=\"[REDACTED:password]\"word",
            ),
            (
                "password=\"\x1b[31mhunt3r\"\x1b[0mword".into(),
                "hunt3r",
                "password=\"[REDACTED:password]\"word",
            ),
            (
                "\"password\": \"\x1b[31mhunt3r\"\x1b[0mword".into(),
                "hunt3r",
                "\"password\": \"[REDACTED:password]\"word",
            ),
            (
                format!("word\u{202c}{tg}\x1b[0m中文"),
                tg,
                "word[REDACTED:telegram_token]中文",
            ),
            // Tier-2 rewrite shifts offsets before Tier-3 runs.
            (
                format!("first\x1b[31m{sk} second\x1b[31mDB_PASS=hunter22"),
                "hunter22",
                "first[REDACTED:api_key] second[REDACTED:env_secret]",
            ),
            // Stripped char before key plus surviving invisible char inside it.
            (
                concat!("word\x1b[31msk-", "\u{200b}FAKEfake0123456789ab").into(),
                "FAKEfake0123456789ab",
                "word[REDACTED:api_key]",
            ),
            // Non-ASCII word char before stripped boundary.
            (format!("中文\u{202c}{aws}"), aws, "中文[REDACTED:aws_key]"),
            // Stripped boundary paired with a JSON-escaped prefix character.
            (
                r#"{"out":"word\u{202c}s\u006b-FAKEfake0123456789ab"}"#
                    .replace(r"\u{202c}", "\u{202c}"),
                "FAKEfake0123456789ab",
                r#"{"out":"word[REDACTED:api_key]"}"#,
            ),
        ] {
            let out = s.scrub(&input);
            assert!(!out.contains(secret), "{input:?} -> {out:?}");
            assert_eq!(out, expected, "{input:?}");
            assert_eq!(s.scrub(&out), out, "idempotent: {input:?}");
        }

        // Split-secret bypasses across stripped control chars remain redacted whole.
        for (input, secret) in [
            (
                concat!("sk-", "\x1b[31mFAKEfake0123456789ab"),
                "FAKEfake0123456789ab",
            ),
            ("AKIA\u{202c}FAKEFAKE01234567", "FAKEFAKE01234567"),
            ("DB_\u{0}PASS=hunter22", "hunter22"),
            (
                concat!("ghp_", "\u{202c}FAKEfake0123456789FAKEfake01"),
                "FAKEfake0123456789",
            ),
        ] {
            let out = s.scrub(input);
            assert!(
                out.starts_with("[REDACTED:") && !out.contains(secret),
                "split key must still redact whole: {input:?} -> {out:?}"
            );
        }

        // Negative controls: ordinary words without removed chars, placeholders,
        // function calls, env refs, trailing whitespace, and allowlist entries.
        for (input, expected) in [
            ("ASIAPACIFICREGION", "ASIAPACIFICREGION"),
            ("FOOAKIAFAKEFAKE01234567", "FOOAKIAFAKEFAKE01234567"),
            (
                "FOOAKIAFAKEFAKE01234567\x1b[0mword",
                "FOOAKIAFAKEFAKE01234567word",
            ),
            ("task-0123456789abcdef0123", "task-0123456789abcdef0123"),
            ("disk-0123456789abcdef0123", "disk-0123456789abcdef0123"),
            ("red \x1b[31mtext\x1b[0m", "red text"),
            ("password=\"\x1b[31mtrue\x1b[0m\"", "password=\"true\""),
            (
                "password=\"f\x1b[0ma\x1b[0ml\x1b[0ms\x1b[0me\"",
                "password=\"false\"",
            ),
            ("password=\"s\x1b[0mt\x1b[0mring\"", "password=\"string\""),
            ("DB_PASS=tr\x1b[31mue", "DB_PASS=true"),
            ("DB_PASS=12\x1b[0m345", "DB_PASS=12345"),
            ("DB_PASS=a\x1b[0mb\x1b[0mcd", "DB_PASS=abcd"),
            ("api-key=\"123\x1b[0m4567\"", "api-key=\"1234567\""),
            ("FIRST_PASS = \x1b[31mauto()", "FIRST_PASS = auto()"),
            ("DB_PASS = \x1b[31m$DB_PASS", "DB_PASS = $DB_PASS"),
            ("DB_PASS=hunter22\x1b[0m next", "[REDACTED:env_secret] next"),
        ] {
            let out = s.scrub(input);
            assert_eq!(out, expected, "{input:?}");
        }

        let allowed = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["my_safe_value".into()],
        })
        .unwrap();
        assert_eq!(
            allowed.scrub("DB_PASS=my_\x1b[31msafe_value"),
            "DB_PASS=my_safe_value"
        );

        // Linear-time adversarial boundary inputs (thousands of stripped
        // escapes inside repetitive runs) must complete quickly without
        // quadratic blowup.
        let allow_sk = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["xsk".into()],
        })
        .unwrap();
        let start = std::time::Instant::now();
        for (san, payload) in [
            (&s, "1\x1b[0m".repeat(2000)),
            (&s, format!("123456:{}", "a\x1b[0m".repeat(2000))),
            (&s, "x\x1b[0mcurl ".repeat(2000)),
            (&s, "A\x1b[0m".repeat(2000)),
            (
                &s,
                format!(
                    "See {}\n{}",
                    concat!("-----BEGIN ", "PRIVATE KEY-----"),
                    "!a\x1b[0m".repeat(2000)
                ),
            ),
            (&s, "a\"\x1b[0m".repeat(2000)),
            (&allow_sk, "x\x1b[0msk-".repeat(2000)),
        ] {
            let _ = san.scrub(&payload);
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "boundary scrub regressed to super-linear time: {:?}",
            start.elapsed()
        );
    }

    /// One long line full of stripped boundaries must not make the quoted
    /// `password` or truncated `private_key` boundary pass search back to the
    /// line start or the key header at every boundary. Before the fix both
    /// were quadratic (about 2.5 s and 4 s per MiB in a release build). Wall
    /// time is too noisy to bound alone, so this compares growth: sixteen times
    /// the input may take about sixteen times as long, not 256 (measured
    /// in a debug build: 16 to 19 after the fix, 46 to 99 before it).
    #[test]
    fn boundary_scrub_is_linear_on_one_long_line() {
        let s = Sanitizer::builtin();
        // A JSON-escaped line break, a key-body line, then a stripped escape
        // glued to a non-base64 character: a boundary on every line.
        let body_line = concat!(r"\nAAAAAAAAAAAAAAAAAAAA", "\x1b[0m_");
        let shapes: [(&str, &str); 8] = [
            ("", "a\"\x1b[0m"),
            // Escapes glued to credentials: every escape view redacts (#3346).
            ("", "\x1b[AKIAFAKEFAKEFAKEFAKE \x1bPASSWORD=x "),
            (concat!("-----BEGIN ", "PRIVATE KEY-----"), body_line),
            ("-----BEGIN CERT----- ", body_line),
            // #3353: repeated glued key/value chains stay linear.
            ("password=", "password:"),
            ("password=", "password=FAKEfake0123"),
            ("password=", "DB_PWD=/a"),
            ("OPENAI_API_KEY=", "token:"),
        ];
        let time = |head: &str, unit: &str, bytes: usize, runs: usize| {
            let payload = format!("{head}{}", unit.repeat(bytes / unit.len()));
            (0..runs)
                .map(|_| {
                    let start = std::time::Instant::now();
                    let _ = s.scrub(&payload);
                    start.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        for (head, unit) in shapes {
            let small = time(head, unit, 32 * 1024, 3);
            let large = time(head, unit, 512 * 1024, 1);
            assert!(
                large < small * 32,
                "boundary scrub grew super-linearly for {unit:?}: {small:?} -> {large:?}"
            );
        }
    }

    /// Issue #3304 item 2: only the ai-memory own-key rule needs the path
    /// token-boundary requirement; other unanchored rules refuse keys glued
    /// after a letter or digit just like `scrub()` redacts them.
    #[test]
    fn path_boundary_applies_only_to_own_key_rule() {
        let s = Sanitizer::builtin();
        let ghp = format!("ghp_{}", "c4n4ry".repeat(6));
        let gh_pat = format!("github_pat_{}", "FAKEfake01234567890123");
        let aiza = concat!("AIza", "SyFAKEfake0123456789abcdef012345");
        let npm = format!("npm_{}", "FAKEfake0123456789".repeat(2));
        let slack = concat!("xoxb-", "1234567890-abcdef1234");
        let google_oauth = concat!("1//", "0gFAKEfake0123456789abcdef");

        for leaky in [
            format!("notes/v2{ghp}.md"),
            format!("notes/x{ghp}.md"),
            format!("notes/v2{gh_pat}.md"),
            format!("notes/x{aiza}.md"),
            format!("notes/v2{npm}.md"),
            format!("notes/v2{slack}.md"),
            format!("notes/x{google_oauth}.md"),
            "notes/v2OPENAI_API_KEY=FAKEfake0123456789.md".into(),
        ] {
            assert!(
                s.path_carries_credential(&leaky),
                "glued key must be refused like text scrub redacts it: {leaky}"
            );
        }

        let custom = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![r"PROJ-[0-9]{6}".into()],
            allowlist: vec![],
        })
        .unwrap();
        assert!(custom.path_carries_credential("notes/v2PROJ-123456.md"));

        // Negative controls: own-key mid-word snake_case names stay admitted.
        for name in [
            "decisions/claim_handoff_before_starting_work_in_parallel_sessions.md",
            "gotchas/teams_should_use_separate_workspaces_per_client.md",
            "notes/streams_merge_order_for_observation_and_vector_rrf.md",
            "notes/Claim_Handoff_Before_Starting_Work_In_Parallel_Sessions_Now.md",
            "notes/sk-learn-pipeline-tuning.md",
            "ops/.aws-setup.md",
        ] {
            assert!(!s.path_carries_credential(name), "{name}");
        }
    }

    /// Issue #3304 item 3: a greedy lowercase word-slug exemption must not
    /// swallow the prefix of a following real credential and hide it.
    #[test]
    fn greedy_word_slug_exemption_does_not_hide_a_following_key() {
        let s = Sanitizer::builtin();
        let ghp_real = concat!("ghp_", "01234567890123456789");
        let npm_real = concat!("npm_", "012345678901234567890123456789012345");
        let whsec_real = concat!("whsec_", "012345678901234567890123");
        let hvs_real = concat!("hvs.", "012345678901234567890123");
        for leaky in [
            format!("notes/ghp_{}{ghp_real}.md", "a".repeat(20)),
            format!("notes/gho_{}{ghp_real}.md", "a".repeat(20)),
            format!("notes/npm_{}{npm_real}.md", "a".repeat(36)),
            format!("notes/whsec_{}{whsec_real}.md", "a".repeat(24)),
            format!("notes/hvs.{}-{hvs_real}.md", "a".repeat(24)),
            // Two chained word slugs before a real key.
            format!(
                "notes/ghp_{}ghp_{}{ghp_real}.md",
                "a".repeat(20),
                "b".repeat(20)
            ),
        ] {
            assert!(
                s.path_carries_credential(&leaky),
                "word-slug exemption must not hide following key: {leaky}"
            );
        }

        // Negative controls: lowercase word slugs with no real key stay admitted.
        for clean in [
            format!("notes/ghp_{}.md", "a".repeat(20)),
            format!("notes/ghp_{}ghp_{}.md", "a".repeat(20), "b".repeat(20)),
            format!("notes/hvs.{}-hvs.{}.md", "a".repeat(24), "b".repeat(24)),
            "notes/sk-learn-pipeline-tuning.md".into(),
        ] {
            assert!(!s.path_carries_credential(&clean), "{clean}");
        }

        // An allowlisted token whose match stops before a following key's
        // prefix must not hide that unallowlisted real key.
        let allowed = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["c4n4ry".into()],
        })
        .unwrap();
        assert!(
            allowed.path_carries_credential(&format!(
                "notes/ghp_c4n4ry{}{ghp_real}.md",
                "a".repeat(14)
            ))
        );
        assert!(
            !allowed.path_carries_credential(&format!("notes/ghp_c4n4ry{}.md", "a".repeat(14)))
        );
    }

    /// Issue #3304 item 4: `path_carries_credential` checks the JSON-escape
    /// view so an escaped key in a raw bootstrap path is caught before durable
    /// progress is stored.
    #[test]
    fn path_carries_credential_checks_json_escaped_paths() {
        let s = Sanitizer::builtin();
        let sk_fake = concat!("sk-", "FAKEfake0123456789ab");
        let hf_real = concat!("hf_", "012345678901234567890123456789");
        let hvs_real = concat!("hvs.", "012345678901234567890123");
        for leaky in [
            format!(
                r"concepts/a\u0069m_{}.md",
                "FAKEfake0123456789FAKEfake0123456789FAKEf"
            ),
            r"concepts/sk\u002dFAKEfake0123456789ab.md".into(),
            r"concepts/ghp\u005f01234567890123456789.md".into(),
            r"concepts/DB_PASS\u003dhunter22.md".into(),
            format!(
                r"concepts/x\u200ba\u0069m_{}.md",
                "FAKEfake0123456789FAKEfake0123456789FAKEf"
            ),
            format!(
                "concepts/a\\u0069\u{202c}m_{}.md",
                "FAKEfake0123456789FAKEfake0123456789FAKEf"
            ),
            // ANSI CSI sequences (ending in letter `m`) and stripped + invisible
            // combinations must still act as boundaries in page paths.
            "notes/word\x1b[31mAKIAFAKEFAKE01234567.md".into(),
            format!("notes/word\x1b[31m{sk_fake}.md"),
            "notes/word\x1b[31mDB_PASS=hunter22.md".into(),
            format!(
                "notes/word\x1b[31maim_{}.md",
                "FAKEfake0123456789FAKEfake0123456789FAKEf"
            ),
            "notes/word\x1b[31ms\\u006b-FAKEfake0123456789ab.md".into(),
            concat!("notes/word\u{202c}sk-", "\u{200b}FAKEfake0123456789ab.md").into(),
            // A literal escape before a key split by an invisible character:
            // decoding glues the key to `A`, so only the undecoded
            // invisible-free view sees it.
            concat!(r"notes/\u0041sk", "\u{200b}-FAKEfake0123456789ab.md").into(),
            // JSON-escaped control characters splitting a key.
            r"concepts/ghp_\u000001234567890123456789.md".into(),
            r"concepts/AKIA\u001b[31mFAKEFAKE01234567.md".into(),
            // Stripped control before a lowercase word slug AND before a
            // following real key on the same left-anchored rule.
            format!(
                "notes/word\x1b[31mhf_{}\x1b[31m{hf_real}.md",
                "a".repeat(30)
            ),
            format!(
                "notes/word\x1b[31mhvs.{}\x1b[31m{hvs_real}.md",
                "a".repeat(24)
            ),
        ] {
            assert!(
                s.path_carries_credential(&leaky),
                "JSON-escaped credential path must be refused: {leaky}"
            );
        }

        // Negative controls: escaped ordinary names stay admitted.
        for clean in [
            r"concepts/claim\u005fhandoff_before_starting_work_in_parallel_sessions.md",
            r"notes/sk\u002dlearn-pipeline-tuning.md",
            "notes/word\x1b[31msk-learn-pipeline-tuning.md",
        ] {
            assert!(!s.path_carries_credential(clean), "{clean}");
        }
    }

    /// Issue #3320: the boundary mode is chosen from each built-in rule's
    /// label and pattern text, so editing a rule could move it to
    /// `BoundaryMode::None` with nothing but behaviour tests to notice. Every
    /// built-in rule, in order, with the mode it must keep.
    #[test]
    fn builtin_rules_keep_their_boundary_mode() {
        use BoundaryMode::*;
        let expected: &[(&str, BoundaryMode)] = &[
            ("private_key", None),
            ("private_key", RightLineEnd),
            ("bearer_token", None),
            ("api_key", LeftAnchored),
            ("stripe_key", LeftAnchored),
            ("github_token", None),
            ("github_token", None),
            ("bedrock_key", None),
            ("gitlab_token", None),
            ("npm_token", None),
            ("pypi_token", None),
            ("ai_memory_key", None),
            ("aws_key", WordBounded),
            ("google_api_key", None),
            ("google_api_key", None),
            ("google_oauth", None),
            ("meta_token", None),
            ("telegram_token", WordBounded),
            ("ghl_token", None),
            ("slack_token", None),
            ("slack_token", None),
            ("jwt", None),
            ("base64_json_token", None),
            ("huggingface_token", LeftAnchored),
            ("webhook_secret", None),
            ("stripe_key", LeftAnchored),
            ("sendgrid_key", LeftAnchored),
            ("vault_token", LeftAnchored),
            ("digitalocean_token", None),
            ("databricks_token", LeftAnchored),
            ("google_oauth", None),
            ("google_oauth", None),
            ("shopify_token", None),
            ("atlassian_token", None),
            ("age_key", None),
            ("webhook_url", None),
            ("webhook_url", None),
            ("url_signature", None),
            ("url_credentials", None),
            ("cli_password", LeftAnchored),
            ("cli_password", LeftAnchored),
            ("url_credentials", None),
            ("password", RightQuoteDelimited),
            ("password", RightQuoteDelimited),
            ("password", None),
            ("password", LeftAnchored),
            ("password", LeftAnchored),
            ("password", LeftAnchored),
            ("auth_header", LeftAnchored),
            ("auth_header", AsciiRunStart),
            ("auth_header", AsciiRunStart),
            ("auth_header", AsciiRunStart),
            ("auth_header", LeftAnchored),
            ("auth_header", LeftAnchored),
            ("auth_header", LeftAnchored),
            ("env_secret", None),
            ("env_secret", AlphaEnvKey),
            ("env_secret", UppercaseEnvKey),
            ("env_secret", UppercaseEnvKey),
            ("password", None),
            ("env_secret", LeftAnchored),
            ("credential_path", None),
            ("credential_path", None),
            ("credential_path", None),
            ("credential_path", None),
            ("credential_path", None),
        ];
        let actual: Vec<(&str, BoundaryMode)> = Sanitizer::builtin()
            .inner
            .patterns
            .iter()
            .map(|p| (p.label, p.boundary_mode))
            .collect();
        assert_eq!(
            actual, expected,
            "a built-in rule changed its boundary mode"
        );
    }

    /// Rebuild `s` with every split operator pattern sent back through the
    /// per-boundary anchored loop it replaced.
    fn with_anchored_custom_loop(s: &Sanitizer) -> Sanitizer {
        let patterns = s
            .inner
            .patterns
            .iter()
            .cloned()
            .map(|mut p| {
                if p.boundary_mode == BoundaryMode::SplitLead {
                    p.boundary_mode = BoundaryMode::LeftAnchored;
                    p.split = None;
                }
                p
            })
            .collect();
        Sanitizer {
            inner: Arc::new(SanitizerInner {
                patterns,
                allowlist: s.inner.allowlist.clone(),
                escapes: s.inner.escapes.clone(),
                ai_memory_key_path_pattern: Arc::new(OnceLock::new()),
                anchored_patterns: Arc::new(OnceLock::new()),
                folded_prefix_patterns: Arc::new(OnceLock::new()),
            }),
        }
    }

    fn custom(patterns: &[&str]) -> Sanitizer {
        Sanitizer::new(&SanitizeConfig {
            extra_patterns: patterns.iter().map(|p| (*p).to_owned()).collect(),
            allowlist: vec!["acme_allowed".into()],
        })
        .expect("valid extra patterns")
    }

    /// Issue #3320: operator patterns whose assertions all sit at the front
    /// take the linear split pass; anything else keeps the anchored loop.
    #[test]
    fn custom_patterns_split_only_when_assertions_lead() {
        for (pattern, mode, has_lead) in [
            ("[a-z]+_key", BoundaryMode::SplitLead, false),
            (r"\bacme_[a-z0-9]{16}", BoundaryMode::SplitLead, true),
            (r"(?m)^\b[A-Za-z0-9]+SECRET", BoundaryMode::SplitLead, true),
            (r"(\bacme_[a-z0-9]{16})", BoundaryMode::LeftAnchored, false),
            (r"\bacme_x|\bacme_y", BoundaryMode::SplitLead, true),
            (r"\bacme_x|zz", BoundaryMode::LeftAnchored, false),
            (r"x?\bacme_[a-z]+", BoundaryMode::LeftAnchored, false),
            (r"\b\b", BoundaryMode::LeftAnchored, false),
            (r"(?:x?)\bacme_[a-z]+", BoundaryMode::LeftAnchored, false),
            (r"[a-z]*\bacme_", BoundaryMode::LeftAnchored, false),
            (r"\bacme_[a-z0-9]{16}\b", BoundaryMode::SplitLead, true),
        ] {
            let s = custom(&[pattern]);
            let p = s.inner.patterns.last().expect("custom pattern");
            assert_eq!(p.boundary_mode, mode, "{pattern}");
            assert_eq!(
                p.split.as_ref().is_some_and(|split| split.lead.is_some()),
                has_lead,
                "{pattern}"
            );
        }
    }

    /// Issue #3320: the split pass finds exactly the spans the per-boundary
    /// anchored loop found, over generated text full of stripped escapes and
    /// control characters glued between word characters.
    #[test]
    fn split_boundary_pass_matches_the_anchored_loop() {
        let patterns = [
            "[a-z]+_key",
            r"\bacme_[a-z0-9]{4,}",
            r"\by[a-z]*",
            r"(?m)^[a-z]+_?key\b",
            r"(?i)\bAKY[a-z0-9]*",
            r"\Bk[ey]+",
            "y[a-z]*|[a-z]+_key",
            "[a-z]*",
            r"\bacme_x|\bacme_y[a-z]*",
            r"\bacme_[a-z0-9]{4}\b",
            r"[a-z]_?\bkey",
        ];
        let pieces = [
            "a",
            "y",
            "k",
            "e",
            "_",
            "key",
            "acme_",
            "acme_allowed",
            "\x1b[0m",
            "\u{7}",
            " ",
            "-",
            "\n",
            "é",
            "9",
            "AKY",
        ];
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for pattern in patterns {
            let split = custom(&[pattern]);
            let anchored = with_anchored_custom_loop(&split);
            let index = split.inner.patterns.len() - 1;
            assert_eq!(
                split.inner.patterns[index].boundary_mode,
                BoundaryMode::SplitLead,
                "{pattern}"
            );
            for _ in 0..400 {
                let len = 1 + (next() % 40) as usize;
                let text: String = (0..len)
                    .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                    .collect();
                let (view, bounds) = split.strip_control_with_boundaries(&text);
                let mut unused = Vec::new();
                let got = split.boundary_view_spans(
                    &view,
                    &bounds,
                    index,
                    &split.inner.patterns[index],
                    &mut unused,
                );
                let want = anchored.boundary_view_spans(
                    &view,
                    &bounds,
                    index,
                    &anchored.inner.patterns[index],
                    &mut unused,
                );
                assert_eq!(got, want, "{pattern} on {text:?}");
                assert_eq!(
                    split.scrub(&text),
                    anchored.scrub(&text),
                    "{pattern} on {text:?}"
                );
            }
        }
    }

    /// Issue #3320: an operator pattern that opens with a greedy class used to
    /// be retried from every stripped-control boundary on one long line, so
    /// its cost grew with the square of the line. A 16x longer line must cost
    /// well under 16x16 the time; the ratio, not wall time, is asserted.
    #[test]
    fn custom_boundary_pass_is_linear_on_one_long_line() {
        let s = custom(&["[a-z]+_key", r"\b[a-z]+_key", r"(?m)^[A-Za-z0-9]+SECRET"]);
        let time = |bytes: usize, runs: usize| {
            let unit = "a\x1b[0m";
            let payload = unit.repeat(bytes / unit.len());
            (0..runs)
                .map(|_| {
                    let start = std::time::Instant::now();
                    let _ = s.scrub(&payload);
                    start.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        // Both sides take the best of three runs, so one slow run on a
        // loaded CI machine does not decide the ratio.
        let small = time(16 * 1024, 3);
        let large = time(256 * 1024, 3);
        assert!(
            large < small * 32,
            "custom boundary scrub grew super-linearly: {small:?} -> {large:?}"
        );

        // The split pass still redacts a key glued after a stripped escape,
        // and leaves the same text alone without one.
        let key = concat!("acme_", "0123456789abcdef");
        let glued = format!("deploy\x1b[0m{key} done");
        let out = custom(&[r"\bacme_[a-z0-9]{16}"]).scrub(&glued);
        assert!(!out.contains(key), "{out}");
        let plain = format!("deploy{key} done");
        assert!(
            custom(&[r"\bacme_[a-z0-9]{16}"])
                .scrub(&plain)
                .contains(key)
        );
    }

    /// A slugifier that lowercases a page title turns `AKIA…` into `akia…`,
    /// which the case-sensitive rules no longer see. Page paths are also
    /// checked against the uppercase-prefix key rules case-insensitively;
    /// text scrub stays case-sensitive.
    #[test]
    fn a_page_path_with_a_lowercased_uppercase_prefix_key_is_refused() {
        let s = Sanitizer::builtin();
        for leaky in [
            concat!("notes/akia", "fake0123fake4567.md"),
            concat!("notes/deploy-asia", "fake0123fake4567-rotation.md"),
            concat!("ops/ASIA", "fake0123FAKE4567.md"),
            concat!("notes/gocspx-", "fake0123456789abcdefgh.md"),
            concat!("notes/atatt3", "xfake0123456789abcdefgh.md"),
            concat!(
                "notes/age-secret-key-1",
                "qqqqqqqqqqqqqqqqqqqq0123456789qqqqqqqqqq.md"
            ),
            concat!("notes/aq.ab", "fake0123456789abcdefghijklmnopq.md"),
            concat!(
                "notes/sg.",
                "fake0123456789abcd.",
                "fake0123456789abcdefghijklmnopqrstuv.md"
            ),
        ] {
            assert!(s.path_carries_credential(leaky), "{leaky}");
        }
        // Every listed rule was found, so renaming one cannot drop it silently.
        assert_eq!(
            s.inner.folded_prefix_patterns.get().map(Vec::len),
            Some(FOLDED_PREFIX_KEYS.len())
        );
        for clean in [
            "notes/asia-pacific-summit-2026.md",
            "notes/asiapacificsummit2026.md",
            "notes/akia-onboarding-checklist.md",
            "notes/akiafakefakefakefake.md",
            "notes/enraizados-2026.md",
            "notes/ideaaggregationpipeline2026.md",
            "notes/sha256-f86d081884c7d659a2feaa0c55ad015a.md",
            "notes/myakiafake0123fake4567.md",
        ] {
            assert!(!s.path_carries_credential(clean), "{clean}");
        }
        let text = concat!("see akia", "fake0123fake4567 here");
        assert_eq!(s.scrub(text), text, "text scrub stays case-sensitive");
        let allowed = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["akiafake0123".into()],
        })
        .expect("allowlist");
        assert!(!allowed.path_carries_credential(concat!("notes/akia", "fake0123fake4567.md")));
    }

    /// #3346: a terminal escape sequence's last byte could be the first
    /// character of a credential glued after it, so the stored text lost it
    /// and no rule matched. Every input the 3.8.4 server or client redacted
    /// (recorded in the shared fixture, which the client's copy of this test
    /// reads too) must stay redacted: plain and glued credentials, interior
    /// controls, JSON escapes, and escape-glued shapes (`\x1bPASSWORD=…`,
    /// `\x1b[AKIA…`, `\x1b[1;2AKIA…`, an escape inside a key).
    #[test]
    fn nothing_the_3_8_4_release_redacted_is_left_visible() {
        let doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/sanitizer_baseline_3_8_4.json"
        ))
        .unwrap();
        let join = |value: &serde_json::Value| -> String {
            value
                .as_array()
                .unwrap()
                .iter()
                .map(|part| part.as_str().unwrap())
                .collect()
        };
        let custom = Sanitizer::new(&SanitizeConfig {
            extra_patterns: doc["extra_patterns"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap().to_owned())
                .collect(),
            allowlist: vec![],
        })
        .unwrap();
        let builtin = s();
        let mut checked = 0;
        for case in doc["cases"].as_array().unwrap() {
            if !(case["server"].as_bool().unwrap() || case["client"].as_bool().unwrap()) {
                continue;
            }
            let name = case["case"].as_str().unwrap();
            let (input, fragment) = (join(&case["input"]), join(&case["fragment"]));
            let sanitizer = if name.starts_with("custom") {
                &custom
            } else {
                &builtin
            };
            let out = sanitizer.scrub(&input);
            assert!(!out.contains(&fragment), "{name}: {input:?} -> {out:?}");
            checked += 1;
        }
        assert!(checked > 400, "only {checked} recorded cases");
    }

    /// #3353: unquoted key/value values stop before a glued recognised key so
    /// both secrets are redacted instead of the first value swallowing the
    /// second key, including backward Tier-3 chains, `scrub_json`,
    /// client->server marker handoff, and false-cut controls.
    #[test]
    fn key_value_values_stop_before_a_glued_recognised_key() {
        let sanitizer = s();
        for (input, secrets, kept) in [
            (
                "password=FAKEfake0123456789onepassword: FAKEfake0123456789two end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "password=FAKEfake0123456789onepassword:FAKEfake0123456789two end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "password=FAKEfake0123456789onepassword=FAKEfake0123456789twopassword=FAKEfake0123456789three end",
                vec![
                    "FAKEfake0123456789one",
                    "FAKEfake0123456789two",
                    "FAKEfake0123456789three",
                ],
                vec![" end"],
            ),
            (
                "password=FAKEfake0123456789one.\x1b[0mpassword: FAKEfake0123456789two end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "password=FAKEfake0123456789one\x1bPASSWORD: FAKEfake0123456789two end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "OPENAI_API_KEY=FAKEfake0123456789onetoken: FAKEfake0123456789FAKEfake012345 end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789FAKEfake012345"],
                vec![" end"],
            ),
            (
                "secret_key_base=FAKEfake0123456789oneMY_KEY=FAKEfake0123456789twotoken: FAKEfake0123456789FAKEfake012345 end",
                vec![
                    "FAKEfake0123456789one",
                    "FAKEfake0123456789two",
                    "FAKEfake0123456789FAKEfake012345",
                ],
                vec![" end"],
            ),
            (
                "word\x07MY_KEY=FAKEfake0123456789onetoken: FAKEfake0123456789FAKEfake012345 end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789FAKEfake012345"],
                vec![" end"],
            ),
            (
                "word\x07token=FAKEfake0123456789onepassword: FAKEfake0123456789two end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789two"],
                vec!["word", " end"],
            ),
            (
                "DB_PASS=FAKEfake0123456789onepassword: FAKEfake0123456789two end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "password=FAKEfake0123456789oneDB_PASS= FAKEfake0123456789two end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "Bearer FAKEfake0123456789onepassword: FAKEfake0123456789two end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "api_key=FAKEfake0123456789oneBearer FAKEfake0123456789FAKEfake012345 end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789FAKEfake012345"],
                vec![" end"],
            ),
            (
                "passphrase=AKIAFAKEFAKEFAKEFAKEtoken=FAKEfake0123456789FAKEfake012345 end",
                vec!["FAKEFAKEFAKEFAKE", "FAKEfake0123456789FAKEfake012345"],
                vec![" end"],
            ),
            (
                "passphrase=AKIAFAKEFAKEFAKEFAKEMY_KEY=FAKEfake0123456789two end",
                vec!["FAKEFAKEFAKEFAKE", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "sk-leak-0123456789abcdef0123\x07password: FAKEfake0123456789two end",
                vec!["0123456789abcdef0123", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "OPENAI_API_KEY=FAKEfake0123456789one\"password\": \"FAKEfake0123456789two\" end",
                vec!["FAKEfake0123456789one", "FAKEfake0123456789two"],
                vec![" end"],
            ),
            (
                "OPENAI_API_KEY=FAKEfake0123456789onepassword=\"FAKEfake0123456789 two words\" end",
                vec!["FAKEfake0123456789one", "two words"],
                vec![" end"],
            ),
        ] {
            let out = sanitizer.scrub(input);
            for secret in &secrets {
                assert!(!out.contains(secret), "{input:?} -> {out:?}");
            }
            for k in &kept {
                assert!(out.contains(k), "{input:?} -> {out:?}");
            }
            assert_eq!(sanitizer.scrub(&out), out, "not idempotent: {input:?}");
        }

        // Short first value spared on pass 1 while the glued second secret is
        // redacted; re-scrubbing folds the marker-adjacent prefix and stabilizes.
        let short_glued = "password=abc.\x1b[1;31mpassword: FAKEfake0123456789two end";
        let out1 = sanitizer.scrub(short_glued);
        assert!(
            !out1.contains("FAKEfake0123456789two") && out1.contains(" end"),
            "{short_glued:?} -> {out1:?}"
        );
        let out2 = sanitizer.scrub(&out1);
        assert_eq!(sanitizer.scrub(&out2), out2, "did not stabilize: {out2:?}");

        // Adjacent server markers under `*_PASS` must stay intact and never
        // split a second `[REDACTED:…]` marker.
        let adjacent_markers = "DB_PASS=[REDACTED:bearer_token][REDACTED:env_secret]";
        assert_eq!(sanitizer.scrub(adjacent_markers), adjacent_markers);
        let repeated_pass = "DB_PASS=DB_PASS=Bearer FAKEfake0123456789aaaDB_PASS=MY_KEY=\x07";
        let repeated_out = sanitizer.scrub(repeated_pass);
        assert!(
            !repeated_out.contains("FAKEfake0123456789aaa"),
            "{repeated_out:?}"
        );
        assert!(!repeated_out.contains("]]"), "{repeated_out:?}");
        assert_eq!(sanitizer.scrub(&repeated_out), repeated_out);

        // Client->server handoff preserves whole markers without leaking or
        // corrupting an already-redacted glued pair.
        let client_out = "OPENAI_API_KEY=[REDACTED]password: [REDACTED] end";
        let server_out = sanitizer.scrub(client_out);
        assert_eq!(server_out, "[REDACTED:env_secret]password: [REDACTED] end");
        assert_eq!(sanitizer.scrub(&server_out), server_out);

        // `scrub_json` redacts glued keys inside string values and keeps JSON.
        let doc = serde_json::json!({
            "log": "password=FAKEfake0123456789onepassword: FAKEfake0123456789two end",
            "ok": 1,
        });
        let scrubbed_doc = sanitizer.scrub_json(doc);
        let log = scrubbed_doc["log"].as_str().unwrap();
        assert!(
            !log.contains("FAKEfake0123456789one")
                && !log.contains("FAKEfake0123456789two")
                && log.ends_with(" end"),
            "{log:?}"
        );
        assert_eq!(scrubbed_doc["ok"], 1);

        // False-cut controls: a single secret containing a key-shaped fragment
        // without a valid following secret stays redacted whole.
        for (input, fragments) in [
            (
                "password=FAKEfake0123456789Password:123 end",
                vec!["FAKEfake0123456789", "Password"],
            ),
            (
                "OPENAI_API_KEY=FAKEfake0123456789token=xyz end",
                vec!["FAKEfake0123456789", "token=xyz"],
            ),
            (
                "OPENAI_API_KEY=FAKEfake0123456789password=true end",
                vec!["FAKEfake0123456789", "password=true"],
            ),
        ] {
            let out = sanitizer.scrub(input);
            for frag in fragments {
                assert!(!out.contains(frag), "{input:?} -> {out:?}");
            }
            assert!(out.ends_with(" end"), "{input:?} -> {out:?}");
        }

        // Allowlist control: stopping before an allowlisted glued key redacts
        // the first secret while keeping the allowlisted second key intact.
        let with_allow = Sanitizer::new(&SanitizeConfig {
            extra_patterns: vec![],
            allowlist: vec!["KEEP_ME_ALLOWED".into()],
        })
        .unwrap();
        let out = with_allow.scrub("password=FAKEfake0123456789oneMY_KEY=KEEP_ME_ALLOWED end");
        assert!(
            !out.contains("FAKEfake0123456789one") && out.contains("KEEP_ME_ALLOWED"),
            "{out:?}"
        );

        // Fuzz server scrub on random glued-key/escape/UTF-8 shapes: no panics,
        // no corrupted markers, and idempotent on re-scrub.
        let pieces = [
            "password=",
            "password: ",
            "PASSWORD: ",
            "token: ",
            "OPENAI_API_KEY=",
            "DB_PASS=",
            "MY_KEY=",
            "Bearer ",
            "FAKEfake0123456789aaa",
            "FAKEfake0123456789FAKEfake012345",
            "sk-leak-0123456789abcdef0123",
            "AKIAFAKEFAKEFAKEFAKE",
            "abc",
            ".",
            "\x1b[0m",
            "\x1b[1;31m",
            "\x1b",
            "\x07",
            "é",
            " ",
        ];
        let mut seed = 0x3353_5e4f_e400_0001u64;
        for _ in 0..5_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let len = 2 + (seed % 6) as usize;
            let mut input = String::new();
            for _ in 0..len {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                input.push_str(pieces[(seed as usize) % pieces.len()]);
            }
            let out = sanitizer.scrub(&input);
            let out2 = sanitizer.scrub(&out);
            for sample in [out.as_str(), out2.as_str()] {
                let mut rest = sample;
                while let Some(at) = rest.find("[REDACTED") {
                    let tail = &rest[at..];
                    let ok = tail.starts_with("[REDACTED:")
                        && tail.find(']').is_some_and(|c| c > "[REDACTED:".len());
                    assert!(ok, "broken marker in {input:?} -> {sample:?}");
                    rest = &tail[1..];
                }
            }
            assert_eq!(
                sanitizer.scrub(&out2),
                out2,
                "did not stabilize: {input:?} -> {out:?} -> {out2:?}"
            );
        }
    }
}
