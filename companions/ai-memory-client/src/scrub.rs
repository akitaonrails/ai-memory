//! Local credential scrub shared by external capture clients.
//!
//! The server sanitizer (`ai-memory-core::sanitize`) re-scrubs everything
//! these clients send; this copy keeps credentials out of the local spool,
//! queue and preview files written before delivery. It follows the same
//! tiered architecture and rules for private keys, overlapping credentials,
//! invisible characters, and one-layer JSON string escapes: key blocks are
//! matched first, overlapping credential/bearer spans are merged before
//! rewriting so inner matches never leave outer fragments in clear, and
//! invisible formatting characters or JSON escapes do not hide a credential.

use regex::Regex;
use std::sync::OnceLock;

/// Which release's rule table a scrub applies.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuleSet {
    Current,
    /// The table 3.7.5 shipped. It misses credentials the current one redacts,
    /// so its output is only ever hashed and compared, never stored or sent.
    V3_7_5,
}

pub fn sanitize_external_text(input: &str) -> String {
    sanitize_text_with(input, RuleSet::Current)
}

pub(crate) fn sanitize_text_with(input: &str, rules: RuleSet) -> String {
    if rules == RuleSet::Current && input.contains('\x1b') {
        // An escape sequence's last byte can be the first character of a
        // credential glued after it (`\x1bPASSWORD=…`, `\x1b[AKIA…`), so two
        // more views are scrubbed: escapes losing only their control
        // characters, as the 3.8.4 client did, and escapes keeping their final
        // byte. Every character either redacts is redacted in the stored text
        // as well.
        let mut stored_origin = Vec::new();
        let (stored, stored_bounds) =
            strip_controls(input, rules, EscapeMode::Whole, Some(&mut stored_origin));
        let views: Vec<_> = [EscapeMode::ControlsOnly, EscapeMode::KeepFinal]
            .into_iter()
            .map(|mode| {
                let mut origin = Vec::new();
                let (text, bounds) = strip_controls(input, rules, mode, Some(&mut origin));
                (mode, text, bounds, origin)
            })
            .filter(|(_, text, ..)| *text != stored)
            .collect();
        if views.is_empty() {
            return scrub_stripped(stored, stored_bounds, rules, None);
        }
        let mut stored_track = RedactionTracker::new(stored.len());
        let out = scrub_stripped(stored, stored_bounds, rules, Some(&mut stored_track));
        let mut in_stored = vec![false; input.len()];
        for &at in &stored_origin {
            in_stored[at] = true;
        }
        // For each input byte, the marker a view redacted it with.
        let mut view_label: Vec<Option<&'static str>> = vec![None; input.len()];
        for (mode, text, bounds, origin) in views {
            let mut track = RedactionTracker::new(text.len());
            let _ = scrub_stripped(text.clone(), bounds, rules, Some(&mut track));
            let mut start = 0;
            while start < text.len() {
                let Some(label) = track.label[start] else {
                    start += 1;
                    continue;
                };
                let mut end = start;
                while end < text.len() && track.label[end].is_some() {
                    end += 1;
                }
                if mode == EscapeMode::ControlsOnly
                    || escapes_sit_in_key(
                        &text.as_bytes()[start..end],
                        &origin[start..end],
                        &in_stored,
                    )
                {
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
        return redact_missed_bytes(&out, &missed);
    }
    let (out, boundaries) = strip_controls(input, rules, EscapeMode::Whole, None);
    scrub_stripped(out, boundaries, rules, None)
}

/// The redaction tiers over control-stripped `out`, optionally recording in
/// `tracker` which of its bytes they redacted.
fn scrub_stripped(
    mut out: String,
    mut boundaries: Vec<usize>,
    rules: RuleSet,
    mut tracker: Option<&mut RedactionTracker>,
) -> String {
    if rules == RuleSet::Current {
        merge_boundaries(&mut boundaries, spelled_escape_boundaries(&out));
    }
    let mut shadows = Shadows::of(&out);
    if rules == RuleSet::Current {
        merge_decoded_escape_boundaries(&out, shadows.as_ref(), &mut boundaries);
    }
    let mut separated = Separated::of(&out, &boundaries);

    // Tier 1 — Private keys: run first while base64 body lines are intact.
    for rule in private_key_patterns() {
        let spans = collect_rule_spans_all(&out, shadows.as_ref(), separated.as_ref(), rule);
        if !spans.is_empty() {
            out = replace_spans(
                &out,
                spans,
                "[REDACTED PRIVATE KEY]",
                &mut boundaries,
                tracker.as_deref_mut(),
            );
            drop(shadows.take());
            shadows = Shadows::of(&out);
            if rules == RuleSet::Current {
                merge_decoded_escape_boundaries(&out, shadows.as_ref(), &mut boundaries);
            }
            separated = Separated::of(&out, &boundaries);
        }
    }

    // Tier 2 — Credential + Bearer group: collect spans for only the secret
    // bytes across all rules against the same snapshot, then merge overlapping
    // spans before rewriting once so an inner match never splits an outer
    // credential or bearer token.
    let mut tier2_spans = Vec::new();
    for rule in credential_patterns()
        .iter()
        .filter(|rule| rules == RuleSet::Current || !rule.added_after_3_7_5)
    {
        let mut spans =
            collect_rule_spans_all(&out, shadows.as_ref(), separated.as_ref(), &rule.rule);
        spans.extend(boundary_rule_spans(&out, &boundaries, rule));
        tier2_spans.extend(
            spans
                .into_iter()
                .map(|(start, end)| (start, end, rule.is_credential)),
        );
    }
    if !tier2_spans.is_empty() {
        out = replace_credential_spans(&out, tier2_spans, &mut boundaries, tracker.as_deref_mut());
        drop(shadows.take());
        shadows = Shadows::of(&out);
        if rules == RuleSet::Current {
            merge_decoded_escape_boundaries(&out, shadows.as_ref(), &mut boundaries);
        }
        separated = Separated::of(&out, &boundaries);
    }

    // Tier 3 — Generic key/value rule: run after Tier 2 so already-redacted
    // markers are preserved and remaining opaque values are redacted. Its
    // names cover the server's `auth_header`, bare `token` and `env_secret`
    // rules. An env-style name ending in `_KEY` must be uppercase: the relay
    // and importer run this scrub over their own request URLs, whose
    // `ingest_key=<sha256>` idempotency hash is not a secret.
    let regex = key_value_pattern(rules);
    let mut kv_spans = collect_key_value_spans(&out, shadows.as_ref(), regex);
    if rules == RuleSet::Current {
        kv_spans.extend(boundary_key_value_spans(&out, &boundaries));
    }
    if let Some(separated) = separated.as_ref() {
        kv_spans.extend(
            collect_key_value_spans(&separated.text, separated.shadows.as_ref(), regex)
                .into_iter()
                .map(|(start, end)| separated.original_span(&out, start, end)),
        );
    }
    if !kv_spans.is_empty() {
        out = replace_spans(&out, kv_spans, "[REDACTED]", &mut boundaries, tracker);
    }

    out
}

/// Terminal escape sequences, removed whole like the server's sanitizer does
/// so their visible tail (`[0m`) cannot glue a word onto a credential.
const ESCAPE_SEQUENCES: &str =
    r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]";

fn escape_sequences() -> &'static Regex {
    static RULE: OnceLock<Regex> = OnceLock::new();
    RULE.get_or_init(|| Regex::new(ESCAPE_SEQUENCES).unwrap())
}

/// How [`strip_controls`] treats a terminal escape sequence, as on the
/// server: the stored text drops each one whole, and the scrub also matches
/// the other two views, because an escape's last byte can be the first
/// character of a credential glued after it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EscapeMode {
    /// Drop the whole sequence (the stored text).
    Whole,
    /// Drop only its control characters, keeping the rest as text.
    ControlsOnly,
    /// Drop the sequence but keep a CSI or two-character escape's final byte.
    KeepFinal,
}

/// The final byte [`EscapeMode::KeepFinal`] keeps: the last character of a
/// CSI or two-character escape that is not itself a control character.
fn keep_final_byte(sequence: &str) -> Option<char> {
    if sequence.starts_with("\x1b]") {
        return None;
    }
    sequence
        .chars()
        .next_back()
        .filter(|c| !is_stripped_control(*c))
}

/// C0 and C1 controls except tab, newline and carriage return, and the bidi
/// overrides: removed rather than replaced, before matching, because a
/// placeholder left inside a credential would split it out of reach of every
/// pattern.
fn is_stripped_control(ch: char) -> bool {
    (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
        || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Remove control characters, terminal escape sequences (current rules only)
/// and characters that hide text. Mirrors the server: with the current rules
/// it also returns the sorted byte offsets in the result where a removal glued
/// two boundary-sensitive characters together, so a removed character still
/// acts as a word boundary (`word\x07AKIA…`). The 3.7.5 rules keep that
/// release's output exactly: no escape-sequence removal and no boundaries.
///
/// `mode` chooses how escape sequences go ([`EscapeMode`]); `origin` records
/// each output byte's input offset.
fn strip_controls(
    input: &str,
    rules: RuleSet,
    mode: EscapeMode,
    mut origin: Option<&mut Vec<usize>>,
) -> (String, Vec<usize>) {
    let current = rules == RuleSet::Current;
    let mut escapes = (current && mode != EscapeMode::ControlsOnly)
        .then(|| escape_sequences().find_iter(input).peekable())
        .into_iter()
        .flatten()
        .peekable();
    let mut out = String::with_capacity(input.len());
    let mut boundaries = Vec::new();
    let mut offset = 0;
    let mut non_escape_offset = 0;
    while offset < input.len() {
        while escapes.peek().is_some_and(|m| m.end() <= offset) {
            escapes.next();
        }
        if let Some(m) = escapes.peek()
            && m.start() == offset
        {
            if boundaries.last() != Some(&out.len()) {
                boundaries.push(out.len());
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
        let Some(ch) = input[offset..].chars().next() else {
            break;
        };
        let next = offset + ch.len_utf8();
        if ch == '\u{1f3f4}' {
            let tags = emoji_tag_run_len(&input[next..]);
            out.push_str(&input[offset..next + tags]);
            if let Some(origin) = origin.as_deref_mut() {
                origin.extend(offset..next + tags);
            }
            offset = next + tags;
            non_escape_offset += ch.len_utf8() + tags;
            continue;
        }
        let hidden_at = if current { non_escape_offset } else { offset };
        if is_stripped_control(ch) || is_hidden_text_char(hidden_at, ch) {
            if boundaries.last() != Some(&out.len()) {
                boundaries.push(out.len());
            }
        } else {
            out.push(ch);
            if let Some(origin) = origin.as_deref_mut() {
                origin.extend(offset..next);
            }
        }
        offset = next;
        non_escape_offset += ch.len_utf8();
    }
    if current {
        boundaries.retain(|&pos| pos > 0 && pos < out.len() && glues_boundary(&out, pos));
    } else {
        boundaries.clear();
    }
    (out, boundaries)
}

/// Whether `c` could glue with an adjacent token character and suppress a
/// `\b`, `[^A-Za-z]` or `[^A-Za-z0-9_-]` rule anchor once a removed character
/// between them is gone.
fn is_boundary_gluing_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '_' | '-')
        || (!c.is_ascii() && !c.is_whitespace() && !is_default_ignorable(c))
}

/// Whether removing a character at `pos` glued two boundary-sensitive
/// characters: token characters on both sides, a quote before a token
/// character, or a JSON escape after one. The server's rule, kept identical.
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

/// `text` with a line break put back at every removed-character boundary, so
/// rules that need a word boundary, a non-letter or a line end there still
/// match. Matched alongside `text` itself, which keeps a credential with a
/// removed character inside it whole; a line break, unlike a synthetic word
/// character, never lengthens a value past a rule's floor because no value
/// class accepts one.
struct Separated {
    text: String,
    /// For each byte of `text`, the byte of the stripped text it came from;
    /// an inserted break maps to the boundary it stands for.
    origin: Vec<usize>,
    /// Byte offsets in `text` of the inserted breaks, ascending.
    inserted: Vec<usize>,
    shadows: Option<Shadows>,
}

impl Separated {
    fn of(text: &str, boundaries: &[usize]) -> Option<Self> {
        if boundaries.is_empty() {
            return None;
        }
        let mut sep = String::with_capacity(text.len() + boundaries.len());
        let mut origin = Vec::with_capacity(text.len() + boundaries.len());
        let mut inserted = Vec::with_capacity(boundaries.len());
        let mut copied = 0;
        for &b in boundaries {
            sep.push_str(&text[copied..b]);
            origin.extend(copied..b);
            inserted.push(sep.len());
            sep.push('\n');
            origin.push(b);
            copied = b;
        }
        sep.push_str(&text[copied..]);
        origin.extend(copied..text.len());
        let shadows = Shadows::of(&sep);
        Some(Self {
            text: sep,
            origin,
            inserted,
            shadows,
        })
    }

    /// Map a span of the separated text back onto the stripped `text`.
    fn original_span(&self, text: &str, start: usize, end: usize) -> (usize, usize) {
        let from = self.origin.get(start).copied().unwrap_or(text.len());
        let to = match end.checked_sub(1) {
            Some(last) if end > start => match self.origin.get(last) {
                Some(&at) if self.inserted.binary_search(&last).is_ok() => at,
                // A copied byte maps one-to-one, so the byte after the
                // span's last byte ends it; `end` sits on a character
                // boundary of the separated text, hence of `text` too.
                Some(&at) => at + 1,
                None => text.len(),
            },
            _ => from,
        };
        (from, to.max(from))
    }
}

/// Rule spans on the stripped text and, when a removed character left a
/// boundary, on its separated view too.
fn collect_rule_spans_all(
    text: &str,
    shadows: Option<&Shadows>,
    separated: Option<&Separated>,
    rule: &SpanRule,
) -> Vec<(usize, usize)> {
    let mut spans = collect_rule_spans(text, shadows, rule);
    if let Some(separated) = separated {
        spans.extend(
            collect_rule_spans(&separated.text, separated.shadows.as_ref(), rule)
                .into_iter()
                .filter_map(|(start, end)| {
                    let (orig_start, orig_end) = separated.original_span(text, start, end);
                    // A synthetic `\n` injected by `Separated` can split a
                    // function-call value (`SHADOW_PASS = createPass(^[[0mgl)`)
                    // before its closing `)`, defeating `is_pass_call`. Check
                    // the unsplit token in `text` before accepting the span.
                    if rule.captures
                        && end < separated.text.len()
                        && separated.inserted.binary_search(&end).is_ok()
                        && orig_end < text.len()
                    {
                        let token_end = text[orig_start..]
                            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
                            .map_or(text.len(), |rel| orig_start + rel);
                        if is_pass_call(&text[..orig_start], &text[orig_start..token_end]) {
                            return None;
                        }
                    }
                    Some((orig_start, orig_end))
                }),
        );
    }
    spans
}

/// How a rule's left anchor can be lost to a removed character, and so how the
/// per-boundary pass retries it. Read off the pattern text once.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoundaryKind {
    /// Starts with a literal after its anchor (`sk-`, `hf_`, `--password`,
    /// `bearer`, a Telegram bot id): an attempt that cannot match fails
    /// within a few bytes.
    Literal,
    /// `\bcurl …`: a failed attempt is not retried inside the same command.
    Curl,
    /// The exact-length AWS key, which also loses its trailing `\b` when a
    /// word is glued after it.
    Aws,
    /// `\b[A-Z][A-Z0-9_]*_(?:PASS|PWD)`: every start inside one uppercase run
    /// shares the run's end, so one attempt answers the run.
    UpperRun,
    /// `.netrc` entries starting with `machine` or `default`.
    Netrc,
    /// npm `_auth` / Docker `"auth"` rules.
    Auth,
}

fn boundary_kind(pattern: &str) -> Option<BoundaryKind> {
    if pattern.starts_with(r"(?:\b|%") {
        Some(BoundaryKind::Aws)
    } else if pattern.starts_with(r"\bcurl") {
        Some(BoundaryKind::Curl)
    } else if pattern.starts_with(r"\b[A-Z][A-Z0-9_]*_(?:PASS|PWD)") {
        Some(BoundaryKind::UpperRun)
    } else if pattern.starts_with(r"\bmachine") || pattern.starts_with(r"(?:\bmachine") {
        Some(BoundaryKind::Netrc)
    } else if pattern.starts_with(r"(?:(?:^|[^A-Za-z0-9])(?i:_auth)") {
        Some(BoundaryKind::Auth)
    } else if pattern.starts_with(r"(?:^|[^A-Za-z]|%")
        || pattern.starts_with(r"(?:^|[\s")
        || pattern.starts_with(r"\b\d{6,10}:")
        || pattern.starts_with(r"(?i)\bbearer")
    {
        Some(BoundaryKind::Literal)
    } else {
        None
    }
}

/// `\A(?:<rule>)` for every credential rule with a [`BoundaryKind`], by rule
/// position.
fn anchored_credential_patterns() -> &'static [Option<(BoundaryKind, Regex)>] {
    static RULES: OnceLock<Vec<Option<(BoundaryKind, Regex)>>> = OnceLock::new();
    RULES.get_or_init(|| {
        credential_patterns()
            .iter()
            .map(|rule| {
                let pattern = rule.rule.regex.as_str();
                let kind = boundary_kind(pattern)?;
                Some((kind, Regex::new(&format!(r"\A(?:{pattern})")).unwrap()))
            })
            .collect()
    })
}

/// The secret span of `re` matched at the very start of `slice`, and the end
/// of the whole match, or `None` (no match, or a placeholder value).
fn anchored_match(re: &Regex, slice: &str, captures: bool) -> Option<(usize, usize, usize)> {
    if !captures {
        let m = re.find(slice)?;
        return Some((m.start(), m.end(), m.end()));
    }
    let caps = re.captures(slice)?;
    let whole = caps.get(0)?;
    if let Some(value) = caps.name("value")
        && is_placeholder_value(&slice[whole.start()..value.start()], value.as_str())
    {
        return None;
    }
    let secret = caps.name("secret").unwrap_or(whole);
    Some((secret.start(), secret.end(), whole.end()))
}

/// Byte offset where the shell command starting at `from` ends.
fn curl_command_end(text: &str, from: usize) -> usize {
    let bytes = text.as_bytes();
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

/// Matches of a left-anchored credential rule that start at a removed-character
/// boundary of the stripped `text`, where the anchor sees the start of the
/// text. Unlike the separated view this keeps a credential whole when another
/// removed character sits inside it. Linear: an attempt either fails within
/// the rule's literal prefix, or skips the boundaries its match, command or
/// uppercase run covers.
fn boundary_rule_spans(
    text: &str,
    boundaries: &[usize],
    rule: &CredentialRule,
) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if boundaries.is_empty() {
        return out;
    }
    let Some(index) = credential_patterns()
        .iter()
        .position(|candidate| std::ptr::eq(candidate, rule))
    else {
        return out;
    };
    let Some((kind, anchored)) = anchored_credential_patterns()
        .get(index)
        .and_then(Option::as_ref)
    else {
        return out;
    };
    let captures = rule.rule.captures;
    if *kind == BoundaryKind::Netrc {
        let Some(last_pw) = text.rfind("password") else {
            return out;
        };
        let is_edited = rule.rule.regex.as_str().contains(r"\r?\n\+");
        if is_edited && !text.contains("\n+") {
            return out;
        }
        let mut dead_comment_end = 0usize;
        let mut dead_comment_mask = 0u16;
        let mut dead_edit_line_end = 0usize;
        let mut cached_block = (0usize, 0usize);
        let mut cur_eol = 0usize;
        let mut idx = 0;
        while idx < boundaries.len() {
            let b = boundaries[idx];
            if b > last_pw {
                break;
            }
            if !(text[b..].starts_with("machine") || text[b..].starts_with("default"))
                || !text[b + 7..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
            {
                idx += 1;
                continue;
            }
            if is_edited && b < dead_edit_line_end {
                idx += 1;
                continue;
            }
            if b >= cur_eol {
                cur_eol = line_end(text, b);
            }
            let eol = cur_eol;
            if b >= dead_comment_end {
                dead_comment_mask = 0;
            }
            let prefix_mask = netrc_eol_prefix_mask(&text[b..eol]);
            let comment_dead =
                b < dead_comment_end && prefix_mask != 0 && (dead_comment_mask & prefix_mask) != 0;
            let slice = if comment_dead {
                &text[b..eol]
            } else {
                &text[b..]
            };
            if let Some((start, end, whole_end)) = anchored_match(anchored, slice, captures) {
                out.push((b + start, b + end));
                let skip_to = b + whole_end;
                idx += 1;
                while idx < boundaries.len() && boundaries[idx] < skip_to {
                    idx += 1;
                }
            } else {
                if is_edited && prefix_mask == (1 << 9) {
                    dead_edit_line_end = dead_edit_line_end.max(eol);
                }
                if !comment_dead && (prefix_mask & ((1 << 9) - 1)) != 0 {
                    let block_end = if eol >= cached_block.0 && eol < cached_block.1 {
                        cached_block.1
                    } else {
                        let end = netrc_comment_block_end(text, eol);
                        if end > eol {
                            cached_block = (eol, end);
                        }
                        end
                    };
                    if block_end > eol {
                        if block_end > dead_comment_end {
                            dead_comment_end = block_end;
                            dead_comment_mask = prefix_mask;
                        } else {
                            dead_comment_mask |= prefix_mask;
                        }
                    }
                }
                idx += 1;
            }
        }
        return out;
    }
    let bytes = text.as_bytes();
    let mut idx = 0;
    while idx < boundaries.len() {
        let b = boundaries[idx];
        idx += 1;
        let mut skip_to = b;
        match kind {
            BoundaryKind::Literal | BoundaryKind::Aws => {
                if let Some((start, end, whole_end)) =
                    anchored_match(anchored, &text[b..], captures)
                {
                    out.push((b + start, b + end));
                    skip_to = b + whole_end;
                } else if *kind == BoundaryKind::Aws {
                    // The key may end at another boundary, glued to a word.
                    let end = b + 20;
                    if end <= text.len()
                        && text.is_char_boundary(end)
                        && boundaries.binary_search(&end).is_ok()
                        && let Some((start, end, _)) =
                            anchored_match(anchored, &text[b..end], captures)
                    {
                        out.push((b + start, b + end));
                    }
                }
                if *kind == BoundaryKind::Aws {
                    // A key ending at this boundary whose start kept its own
                    // anchor: one preceding character (or `%XX`) stays in the
                    // slice so a glued word still blocks it.
                    if b >= 20 && text.is_char_boundary(b - 20) {
                        let key_start = b - 20;
                        let from = if key_start >= 3 && bytes[key_start - 3] == b'%' {
                            key_start - 3
                        } else {
                            text[..key_start]
                                .chars()
                                .next_back()
                                .map_or(0, |c| key_start - c.len_utf8())
                        };
                        if let Some(caps) = rule.rule.regex.captures(&text[from..b])
                            && let Some(secret) = caps.name("secret")
                            && from + secret.end() == b
                        {
                            out.push((from + secret.start(), b));
                        }
                    }
                }
            }
            BoundaryKind::Curl => {
                if !text[b..].starts_with("curl") {
                    continue;
                }
                let cmd_end = curl_command_end(text, b);
                skip_to = cmd_end;
                if let Some((start, end, whole_end)) =
                    anchored_match(anchored, &text[b..cmd_end], captures)
                {
                    out.push((b + start, b + end));
                    skip_to = skip_to.max(b + whole_end);
                }
            }
            BoundaryKind::UpperRun => {
                if !bytes[b].is_ascii_uppercase() {
                    continue;
                }
                let run_end = b + bytes[b..]
                    .iter()
                    .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || **c == b'_')
                    .count();
                let caps = anchored.captures(&text[b..]);
                let whole = caps.as_ref().and_then(|caps| caps.get(0));
                let value = caps.as_ref().and_then(|caps| caps.name("value"));
                match (whole, value) {
                    (Some(_), Some(value))
                        if is_placeholder_value(&text[b..b + value.start()], value.as_str()) =>
                    {
                        // A placeholder can depend on the key holding `PWD`:
                        // retry once from past the last one.
                        skip_to = text[b..run_end]
                            .rfind("PWD")
                            .map_or(run_end, |at| b + at + 1);
                    }
                    (Some(whole), _) => {
                        let secret = caps
                            .as_ref()
                            .and_then(|caps| caps.name("secret"))
                            .unwrap_or(whole);
                        out.push((b + secret.start(), b + secret.end()));
                        skip_to = b + whole.end();
                    }
                    (None, _) => skip_to = run_end,
                }
            }
            BoundaryKind::Netrc => unreachable!("handled above"),
            BoundaryKind::Auth => {
                if !matches!(bytes[b], b'_' | b'"' | b'\'' | b'\\') {
                    continue;
                }
                if let Some((start, end, whole_end)) =
                    anchored_match(anchored, &text[b..], captures)
                {
                    out.push((b + start, b + end));
                    skip_to = b + whole_end;
                }
            }
        }
        while idx < boundaries.len() && boundaries[idx] < skip_to {
            idx += 1;
        }
    }
    out
}

/// `\A(?:<key/value rule>)` for the current rules.
fn anchored_key_value_pattern() -> &'static Regex {
    static RULE: OnceLock<Regex> = OnceLock::new();
    RULE.get_or_init(|| {
        Regex::new(&format!(
            r"\A(?:{})",
            key_value_pattern(RuleSet::Current).as_str()
        ))
        .unwrap()
    })
}

/// Name characters of the key/value rule, Unicode case folding included
/// (`(?i)` lets `s` match `ſ` and `k` match the Kelvin sign).
fn is_key_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '\u{17f}' | '\u{212a}')
}

/// Key/value matches whose name starts at a removed-character boundary of the
/// stripped `text`. A name runs to the end of its run of name characters (the
/// delimiter after it is never one), so every boundary in a run shares the
/// same tail. A start more than [`NEAR`] bytes before that end is too long for
/// the fixed names, and its outcome depends only on its first character and on
/// whether the rest of the run is all uppercase or holds no `-`: one attempt
/// per such signature answers the whole run, keeping the pass linear.
fn boundary_key_value_spans(text: &str, boundaries: &[usize]) -> Vec<(usize, usize)> {
    const NEAR: usize = 32;
    let mut out = Vec::new();
    if boundaries.is_empty() {
        return out;
    }
    let anchored = anchored_key_value_pattern();
    let delimiter = {
        static RULE: OnceLock<Regex> = OnceLock::new();
        RULE.get_or_init(|| Regex::new(r#"\A(?:\\*"|')?\s*(?:=>|[:=])"#).unwrap())
    };
    // The current run: its end, whether a delimiter follows it, the last
    // position of a character outside `[A-Z0-9_]` and of a `-` in it, and the
    // far-zone signatures already tried without a match.
    let mut run_end = 0;
    let mut run_keyed = false;
    let mut last_not_upper: Option<usize> = None;
    let mut last_dash: Option<usize> = None;
    let mut failed: Vec<(u8, bool, bool)> = Vec::new();
    let mut idx = 0;
    while idx < boundaries.len() {
        let b = boundaries[idx];
        idx += 1;
        if b >= run_end {
            run_end = b;
            last_not_upper = None;
            last_dash = None;
            failed.clear();
            for (at, c) in text[b..].char_indices() {
                if !is_key_name_char(c) {
                    break;
                }
                if !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
                    last_not_upper = Some(b + at);
                }
                if c == '-' {
                    last_dash = Some(b + at);
                }
                run_end = b + at + c.len_utf8();
            }
            run_keyed = run_end > b && delimiter.is_match(&text[run_end..]);
        }
        if !run_keyed || !text.is_char_boundary(b) {
            continue;
        }
        let signature = (run_end - b > NEAR).then(|| {
            let class = match text[b..].chars().next() {
                Some(c) if c.is_ascii_uppercase() => 0,
                Some(c) if c.is_ascii_digit() => 1,
                Some('_') => 2,
                Some('-') => 3,
                _ => 4,
            };
            (
                class,
                last_not_upper.is_none_or(|at| at < b),
                last_dash.is_none_or(|at| at < b),
            )
        });
        if signature.is_some_and(|sig| failed.contains(&sig)) {
            continue;
        }
        let span = anchored.captures(&text[b..]).and_then(|caps| {
            let value = caps.name("value")?;
            let floor = if caps.name("auth").is_some() { 8 } else { 6 };
            let whole_end = caps.get(0)?.end();
            let keep = value.as_str().chars().count() < floor
                || [
                    "[REDACTED]",
                    "[REDACTED CREDENTIAL]",
                    "[REDACTED PRIVATE KEY]",
                ]
                .contains(&value.as_str());
            Some((value.start(), value.end(), whole_end, keep))
        });
        match span {
            Some((start, end, whole_end, false)) => {
                out.push((b + start, b + end));
                let skip_to = b + whole_end;
                while idx < boundaries.len() && boundaries[idx] < skip_to {
                    idx += 1;
                }
            }
            // A value under the floor can still clear a later start whose
            // name takes the lower floor, so it does not end the run.
            _ => {
                if let Some(sig) = signature {
                    failed.push(sig);
                }
            }
        }
    }
    out
}

/// Which bytes of a scrub's starting text each rewrite redacted, and with
/// which marker: lets the scrub carry the redactions of one view of the input
/// onto another. The server keeps the same structure.
struct RedactionTracker {
    /// For each byte of the current text, its offset in the starting text, or
    /// [`RedactionTracker::MARKER`] for a byte of a redaction marker.
    origin: Vec<usize>,
    /// For each byte of the starting text, the marker that redacted it.
    label: Vec<Option<&'static str>>,
}

impl RedactionTracker {
    const MARKER: usize = usize::MAX;

    fn new(len: usize) -> Self {
        Self {
            origin: (0..len).collect(),
            label: vec![None; len],
        }
    }

    /// Follow a rewrite that replaced each merged `(start, end, marker_len,
    /// marker)` span of the current text.
    fn rewrite(&mut self, merged: &[(usize, usize, usize, &'static str)]) {
        let mut next = Vec::with_capacity(self.origin.len());
        let mut copied = 0;
        for &(start, end, marker_len, marker) in merged {
            next.extend_from_slice(&self.origin[copied..start]);
            for &at in &self.origin[start..end] {
                if let Some(slot) = self.label.get_mut(at) {
                    slot.get_or_insert(marker);
                }
            }
            next.extend(std::iter::repeat_n(Self::MARKER, marker_len));
            copied = end;
        }
        next.extend_from_slice(&self.origin[copied..]);
        self.origin = next;
    }
}

/// Whether every byte of a redacted `run` that only an escape sequence
/// supplied (its input offset, from `origin`, is missing from the stored
/// text) sits before the run's first `=` or `:`. Escape bytes inside a value
/// would otherwise turn a placeholder (`DB_PASS=\x1b[0m(empty)`) into a
/// secret. As on the server.
fn escapes_sit_in_key(run: &[u8], origin: &[usize], in_stored: &[bool]) -> bool {
    let key_end = run
        .iter()
        .position(|b| matches!(b, b'=' | b':'))
        .unwrap_or(run.len());
    origin[key_end..].iter().all(|&at| in_stored[at])
}

/// Byte length of a textual escape introducer at `bytes[at..]` (`\u001b`,
/// `\x1b`, `\033`, `\e` for ESC; `\u0007`, `\x07`, `\007` for BEL), and
/// whether it spells ESC. Mirrors the server.
fn spelled_escape_introducer(bytes: &[u8], at: usize) -> Option<(usize, bool)> {
    if bytes.get(at) != Some(&b'\\') {
        return None;
    }
    match bytes.get(at + 1)? {
        b'e' => Some((2, true)),
        b'x' => {
            let hi = *bytes.get(at + 2)?;
            let lo = *bytes.get(at + 3)?;
            if hi == b'1' && matches!(lo, b'b' | b'B') {
                Some((4, true))
            } else if hi == b'0' && lo == b'7' {
                Some((4, false))
            } else {
                None
            }
        }
        b'0' => {
            if bytes.get(at + 2..at + 4) == Some(b"33") {
                Some((4, true))
            } else if bytes.get(at + 2..at + 4) == Some(b"07") {
                Some((4, false))
            } else {
                None
            }
        }
        b'u' => {
            if bytes.get(at + 2..at + 5) == Some(b"001")
                && matches!(bytes.get(at + 5), Some(b'b' | b'B'))
            {
                Some((6, true))
            } else if bytes.get(at + 2..at + 6) == Some(b"0007") {
                Some((6, false))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn push_esc_follower_boundaries(bytes: &[u8], intro_end: usize, out: &mut Vec<usize>) {
    out.push(intro_end);
    match bytes.get(intro_end) {
        Some(&b'[') => {
            let mut p = intro_end + 1;
            while p < bytes.len() && matches!(bytes[p], b'0'..=b'9' | b';' | b'?') {
                p += 1;
            }
            while p < bytes.len() && (0x20..=0x2f).contains(&bytes[p]) {
                p += 1;
            }
            if let Some(&final_byte) = bytes.get(p)
                && (0x40..=0x7e).contains(&final_byte)
                && final_byte != b'\\'
            {
                out.push(p);
                out.push(p + 1);
            }
        }
        Some(b'(' | b')' | b'*' | b'+')
            if bytes
                .get(intro_end + 1)
                .is_some_and(u8::is_ascii_alphanumeric) =>
        {
            out.push(intro_end + 2);
        }
        Some(b'@'..=b'Z' | b'^' | b'_' | b'7' | b'8') => {
            out.push(intro_end + 1);
        }
        _ => {}
    }
}

fn glues_caret_csi_boundary(text: &str, pos: usize) -> bool {
    text[pos..].starts_with("^[[")
        && text[..pos].chars().next_back().is_some_and(|prev| {
            is_boundary_gluing_char(prev) || matches!(prev, '"' | '\'' | '+' | '/' | '=')
        })
}

fn netrc_eol_prefix_mask(line: &str) -> u16 {
    let mut parts = line.split_whitespace();
    let Some(first) = parts.next() else {
        return 0;
    };
    let is_dotted = |host: &str| host == "localhost" || host.contains('.') || host.contains(':');
    let (dotted, mut state) = if first == "machine" {
        let Some(host) = parts.next() else {
            return 0;
        };
        if host.contains('"') || host.contains('\\') {
            return 0;
        }
        (is_dotted(host), 0u8)
    } else if first == "default" {
        (false, 0u8)
    } else {
        return 0;
    };
    let mut has_login = false;
    while let Some(tok) = parts.next() {
        match (state, tok) {
            (0, "login") => {
                let Some(user) = parts.next() else {
                    return 0;
                };
                if user.contains('"') || user.contains('\\') {
                    return 0;
                }
                has_login = true;
                state = 1;
            }
            (0, "account") if dotted => {
                let Some(acct) = parts.next() else {
                    return 0;
                };
                if acct.contains('"') || acct.contains('\\') {
                    return 0;
                }
                state = 2;
            }
            (1, "account") => {
                let Some(acct) = parts.next() else {
                    return 0;
                };
                if acct.contains('"') || acct.contains('\\') {
                    return 0;
                }
                state = 2;
            }
            (0..=2, "password") if dotted || has_login => {
                if parts.next().is_none() {
                    return if dotted && has_login { 1 << 7 } else { 1 << 8 };
                }
                return if dotted && has_login { 1 << 9 } else { 0 };
            }
            _ => return 0,
        }
    }
    match (dotted, has_login, state == 2) {
        (true, false, false) => 1 << 0,
        (true, false, true) => 1 << 1,
        (false, false, false) => 1 << 2,
        (true, true, false) => 1 << 3,
        (true, true, true) => 1 << 4,
        (false, true, false) => 1 << 5,
        (false, true, true) => 1 << 6,
        (false, false, true) => 0,
    }
}

fn line_end(text: &str, from: usize) -> usize {
    text[from..].find('\n').map_or(text.len(), |rel| from + rel)
}

fn netrc_comment_block_end(text: &str, after_eol: usize) -> usize {
    let bytes = text.as_bytes();
    let mut pos = after_eol;
    while pos < bytes.len() && bytes[pos] == b'\n' {
        let line_start = pos + 1;
        let next_eol = line_end(text, line_start);
        let mut p = line_start;
        if bytes.get(p).is_some_and(|&b| matches!(b, b'+' | b'-')) {
            p += 1;
        } else {
            let mut q = p;
            while q < next_eol && matches!(bytes[q], b' ' | b'\t') {
                q += 1;
            }
            let d0 = q;
            while q < next_eol && bytes[q].is_ascii_digit() {
                q += 1;
            }
            if q > d0 {
                if bytes.get(q).is_some_and(|&b| matches!(b, b'\t' | b':')) {
                    p = q + 1;
                } else if text[q..next_eol].starts_with('→') {
                    p = q + '→'.len_utf8();
                }
            }
        }
        while p < next_eol && matches!(bytes[p], b' ' | b'\t' | b'\r') {
            p += 1;
        }
        if p == next_eol || bytes[p] == b'#' {
            pos = next_eol;
        } else {
            break;
        }
    }
    pos
}

fn merge_decoded_escape_boundaries(
    out: &str,
    shadows: Option<&Shadows>,
    boundaries: &mut Vec<usize>,
) {
    let Some(shadow) = shadows else {
        return;
    };
    let decoded = raw_escape_boundaries(&shadow.fused.text);
    if decoded.is_empty() {
        return;
    }
    let mapped: Vec<usize> = decoded
        .into_iter()
        .filter_map(|sb| shadow.fused.origin.get(sb).copied())
        .filter(|&pos| pos > 0 && pos < out.len() && out.is_char_boundary(pos))
        .collect();
    merge_boundaries(boundaries, mapped);
}

fn spelled_escape_boundaries(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    if !bytes.iter().any(|&b| b == b'\\' || b == b'^') {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some((len, is_esc)) = spelled_escape_introducer(bytes, i) {
                let intro_end = i + len;
                if is_esc {
                    push_esc_follower_boundaries(bytes, intro_end, &mut out);
                } else {
                    out.push(intro_end);
                }
                i = intro_end;
                continue;
            }
        } else if bytes[i] == b'^' && bytes.get(i + 1..i + 3) == Some(b"[[") {
            let mut p = i + 3;
            while p < bytes.len() && matches!(bytes[p], b'0'..=b'9' | b';' | b'?') {
                p += 1;
            }
            while p < bytes.len() && (0x20..=0x2f).contains(&bytes[p]) {
                p += 1;
            }
            if let Some(&final_byte) = bytes.get(p)
                && (0x40..=0x7e).contains(&final_byte)
                && final_byte != b'\\'
            {
                out.push(i);
                out.push(p);
                out.push(p + 1);
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    out.sort_unstable();
    out.dedup();
    out.retain(|&pos| {
        pos > 0
            && pos < text.len()
            && text.is_char_boundary(pos)
            && (glues_boundary(text, pos) || glues_caret_csi_boundary(text, pos))
    });
    out
}

fn raw_escape_boundaries(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    if !bytes.contains(&0x1b) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (i, &b) in bytes.iter().enumerate() {
        if b == 0x1b {
            push_esc_follower_boundaries(bytes, i + 1, &mut out);
        }
    }
    out.sort_unstable();
    out.dedup();
    out.retain(|&pos| {
        pos > 0 && pos < text.len() && text.is_char_boundary(pos) && glues_boundary(text, pos)
    });
    out
}

fn merge_boundaries(base: &mut Vec<usize>, extra: Vec<usize>) {
    if extra.is_empty() {
        return;
    }
    base.extend(extra);
    base.sort_unstable();
    base.dedup();
}

/// End byte offset of a client or server redaction marker starting at `start`,
/// or `None`. Mirrors the server.
fn redaction_marker_end(bytes: &[u8], start: usize) -> Option<usize> {
    let rest = bytes.get(start..)?.strip_prefix(b"[REDACTED")?;
    if rest.starts_with(b"]") {
        return Some(start + 10);
    }
    if rest.starts_with(b" CREDENTIAL]") {
        return Some(start + 21);
    }
    if rest.starts_with(b" PRIVATE KEY]") {
        return Some(start + 22);
    }
    if let Some(after_colon) = rest.strip_prefix(b":") {
        let label_len = after_colon
            .iter()
            .take_while(|b| b.is_ascii_lowercase() || **b == b'_')
            .count();
        if label_len > 0 && after_colon.get(label_len) == Some(&b']') {
            return Some(start + 9 + 1 + label_len + 1);
        }
    }
    None
}

fn collect_redaction_markers(text: &str) -> Vec<(usize, usize)> {
    if !text.contains("[REDACTED") {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut markers = Vec::new();
    let mut at = 0;
    while let Some(rel) = text[at..].find("[REDACTED") {
        let start = at + rel;
        if let Some(end) = redaction_marker_end(bytes, start) {
            markers.push((start, end));
            at = end;
        } else {
            at = start + 1;
        }
    }
    markers
}

fn whole_markers(
    markers: &[(usize, usize)],
    (mut start, mut end): (usize, usize),
) -> (usize, usize) {
    if markers.is_empty() || start >= end {
        return (start, end);
    }
    let si = markers.partition_point(|&(_, m_end)| m_end <= start);
    if let Some(&(m_start, m_end)) = markers.get(si)
        && m_start < start
        && start < m_end
    {
        start = m_start;
    }
    let ei = markers.partition_point(|&(m_start, _)| m_start < end);
    if let Some(&(m_start, m_end)) = ei.checked_sub(1).and_then(|i| markers.get(i))
        && m_start < end
        && end < m_end
    {
        end = m_end;
    }
    (start, end)
}

/// Replace each run of `text` bytes that `missed` marks (one entry per byte)
/// with the run's first marker.
fn redact_missed_bytes(text: &str, missed: &[Option<&'static str>]) -> String {
    if missed.iter().all(Option::is_none) {
        return text.to_owned();
    }
    let markers = collect_redaction_markers(text);
    let mut spans: Vec<(usize, usize, &'static str)> = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let Some(marker) = missed.get(at).copied().flatten() else {
            at += 1;
            continue;
        };
        let mut end = at;
        while end < text.len() && missed.get(end).copied().flatten().is_some() {
            end += 1;
        }
        // Redacted bytes come in whole characters; widen defensively anyway.
        let start = (0..=at)
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0);
        let end = (end..=text.len())
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(text.len());
        let (start, end) = whole_markers(&markers, (start, end));
        if let Some(last) = spans.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            spans.push((start, end, marker));
        }
        at = end;
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (start, end, marker) in spans {
        out.push_str(&text[copied..start]);
        out.push_str(marker);
        copied = end;
    }
    out.push_str(&text[copied..]);
    out
}

/// Move `boundaries` across a rewrite that replaced each merged
/// `(start, end, marker_len)` span: a boundary inside a replaced span goes,
/// one after it shifts by the length change, and one the rewrite no longer
/// leaves between two token characters is dropped.
fn remap_boundaries(
    boundaries: &mut Vec<usize>,
    merged: &[(usize, usize, usize, &'static str)],
    out: &str,
) {
    if boundaries.is_empty() {
        return;
    }
    let mut remapped = Vec::with_capacity(boundaries.len());
    let mut next = 0;
    let mut shift: isize = 0;
    for &b in boundaries.iter() {
        while let Some(&(start, end, marker_len, _)) = merged.get(next) {
            if end > b {
                break;
            }
            shift += marker_len as isize - (end - start) as isize;
            next += 1;
        }
        if merged.get(next).is_some_and(|&(start, ..)| start < b) {
            continue;
        }
        let Ok(at) = usize::try_from(b as isize + shift) else {
            continue;
        };
        remapped.push(at);
    }
    remapped.retain(|&pos| {
        pos > 0
            && pos < out.len()
            && out.is_char_boundary(pos)
            && (glues_boundary(out, pos) || glues_caret_csi_boundary(out, pos))
    });
    *boundaries = remapped;
}

/// Transport view of `text` with origin byte offsets so matches map back to
/// the original slice.
struct Shadow {
    text: String,
    origin: Vec<usize>,
}

/// Transport views of `text`:
/// - `fused` decodes one layer of JSON string escapes and drops
///   `is_default_ignorable` characters.
/// - `decoded_only` decodes JSON string escapes while preserving
///   `is_default_ignorable` characters as word/token boundaries; built only
///   when `text` both decoded an escape and dropped an ignorable character.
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
    fn original_span(&self, text: &str, start: usize, end: usize) -> (usize, usize) {
        let from = self.origin.get(start).copied().unwrap_or(text.len());
        let to = match end.checked_sub(1).and_then(|last| self.origin.get(last)) {
            Some(&last) if end > start => last + source_len_at(text, last),
            _ => from,
        };
        (from, to)
    }
}

fn source_len_at(text: &str, index: usize) -> usize {
    json_escape_at(text.as_bytes(), index).map_or_else(
        || text[index..].chars().next().map_or(0, char::len_utf8),
        |(_, len)| len,
    )
}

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

fn json_hex_unit(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at + 4)?.iter().try_fold(0, |unit, b| {
        Some((unit << 4) | char::from(*b).to_digit(16)?)
    })
}

/// Widen `span` so neither end falls between a backslash and the character it
/// escapes.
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

fn spans_on_view(text: &str, shadow: Option<&Shadow>, rule: &SpanRule) -> Vec<(usize, usize)> {
    let view = shadow.map_or(text, |shadow| shadow.text.as_str());
    let map_span = |start: usize, end: usize| match shadow {
        Some(shadow) => shadow.original_span(text, start, end),
        None => (start, end),
    };
    if rule.captures {
        rule.regex
            .captures_iter(view)
            .filter_map(|caps| {
                let whole = caps.get(0)?;
                if let Some(value) = caps.name("value")
                    && is_placeholder_value(&view[whole.start()..value.start()], value.as_str())
                {
                    return None;
                }
                Some(caps.name("secret").unwrap_or(whole))
            })
            .map(|m| map_span(m.start(), m.end()))
            .collect()
    } else {
        rule.regex
            .find_iter(view)
            .map(|m| map_span(m.start(), m.end()))
            .collect()
    }
}

fn collect_rule_spans(
    text: &str,
    shadows: Option<&Shadows>,
    rule: &SpanRule,
) -> Vec<(usize, usize)> {
    let mut spans = spans_on_view(text, shadows.map(|s| &s.fused), rule);
    if let Some(shadows) = shadows {
        if let Some(decoded_only) = shadows.decoded_only.as_ref() {
            spans.extend(spans_on_view(text, Some(decoded_only), rule));
        }
        spans.extend(spans_on_view(text, None, rule));
    }
    spans
}

fn key_value_spans_on_view(
    text: &str,
    shadow: Option<&Shadow>,
    regex: &Regex,
) -> Vec<(usize, usize)> {
    let view = shadow.map_or(text, |shadow| shadow.text.as_str());
    let map_span = |start: usize, end: usize| match shadow {
        Some(shadow) => shadow.original_span(text, start, end),
        None => (start, end),
    };
    regex
        .captures_iter(view)
        .filter_map(|captures| {
            let value = captures.name("value")?;
            // An auth-word name takes the server's 8-character floor, so a
            // short literal such as `Access-Control-Allow-Credentials:
            // include` is not lost before it reaches the server.
            let floor = if captures.name("auth").is_some() {
                8
            } else {
                6
            };
            if value.as_str().chars().count() < floor
                || [
                    "[REDACTED]",
                    "[REDACTED CREDENTIAL]",
                    "[REDACTED PRIVATE KEY]",
                ]
                .contains(&value.as_str())
            {
                return None;
            }
            Some(map_span(value.start(), value.end()))
        })
        .collect()
}

fn collect_key_value_spans(
    text: &str,
    shadows: Option<&Shadows>,
    regex: &Regex,
) -> Vec<(usize, usize)> {
    let mut spans = key_value_spans_on_view(text, shadows.map(|s| &s.fused), regex);
    if let Some(shadows) = shadows {
        if let Some(decoded_only) = shadows.decoded_only.as_ref() {
            spans.extend(key_value_spans_on_view(text, Some(decoded_only), regex));
        }
        spans.extend(key_value_spans_on_view(text, None, regex));
    }
    spans
}

fn replace_spans(
    text: &str,
    spans: Vec<(usize, usize)>,
    marker: &'static str,
    boundaries: &mut Vec<usize>,
    tracker: Option<&mut RedactionTracker>,
) -> String {
    let markers = collect_redaction_markers(text);
    let mut spans: Vec<_> = spans
        .into_iter()
        .map(|span| whole_escapes(text, whole_markers(&markers, span)))
        .collect();
    spans.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut merged = Vec::new();
    let mut copied = 0;
    let mut spans = spans.into_iter().peekable();
    while let Some((start, mut end)) = spans.next() {
        while let Some(&(next_start, next_end)) = spans.peek() {
            if next_start >= end {
                break;
            }
            end = end.max(next_end);
            spans.next();
        }
        out.push_str(&text[copied..start]);
        out.push_str(marker);
        merged.push((start, end, marker.len(), marker));
        copied = end;
    }
    out.push_str(&text[copied..]);
    remap_boundaries(boundaries, &merged, &out);
    if let Some(tracker) = tracker {
        tracker.rewrite(&merged);
    }
    out
}

fn replace_credential_spans(
    text: &str,
    spans: Vec<(usize, usize, bool)>,
    boundaries: &mut Vec<usize>,
    tracker: Option<&mut RedactionTracker>,
) -> String {
    let markers = collect_redaction_markers(text);
    let mut spans: Vec<_> = spans
        .into_iter()
        .map(|(start, end, is_credential)| {
            let (start, end) = whole_escapes(text, whole_markers(&markers, (start, end)));
            (start, end, is_credential)
        })
        .collect();
    spans.sort_unstable_by_key(|&(start, end, _)| (start, end));
    let mut out = String::with_capacity(text.len());
    let mut merged = Vec::new();
    let mut copied = 0;
    let mut spans = spans.into_iter().peekable();
    while let Some((start, mut end, mut is_credential)) = spans.next() {
        while let Some(&(next_start, next_end, next_is_credential)) = spans.peek() {
            if next_start >= end {
                break;
            }
            end = end.max(next_end);
            is_credential |= next_is_credential;
            spans.next();
        }
        let marker = if is_credential {
            "[REDACTED CREDENTIAL]"
        } else {
            "[REDACTED]"
        };
        out.push_str(&text[copied..start]);
        out.push_str(marker);
        merged.push((start, end, marker.len(), marker));
        copied = end;
    }
    out.push_str(&text[copied..]);
    remap_boundaries(boundaries, &merged, &out);
    if let Some(tracker) = tracker {
        tracker.rewrite(&merged);
    }
    out
}

/// Tag characters outside an emoji flag sequence, the invisible math
/// operators, and a byte-order mark after the start of the text: characters
/// whose only realistic use in captured text is hiding it.
const fn is_hidden_text_char(offset: usize, ch: char) -> bool {
    matches!(ch, '\u{2061}'..='\u{2064}' | '\u{e0000}'..='\u{e007f}')
        || (ch == '\u{feff}' && offset > 0)
}

/// Unicode `Default_Ignorable_Code_Point` (UAX #44), the same set the server
/// sanitizer ignores while matching.
const fn is_default_ignorable(ch: char) -> bool {
    matches!(ch,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
        | '\u{ffa0}' | '\u{fff0}'..='\u{fff8}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// Byte length of the tag run that completes an emoji flag sequence at the
/// start of `rest` (tag letters, then the cancel tag), or 0.
fn emoji_tag_run_len(rest: &str) -> usize {
    let mut len = 0;
    for ch in rest.chars() {
        match ch {
            '\u{e0020}'..='\u{e007e}' => len += ch.len_utf8(),
            '\u{e007f}' if len > 0 => return len + ch.len_utf8(),
            _ => return 0,
        }
    }
    0
}

/// Mirrors the server: whether the `value` group of a password rule holds no password: a boolean or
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

struct SpanRule {
    regex: Regex,
    captures: bool,
}

impl SpanRule {
    fn new(pattern: &str) -> Self {
        let regex = Regex::new(pattern).unwrap();
        let captures = regex
            .capture_names()
            .any(|name| matches!(name, Some("secret" | "value")));
        Self { regex, captures }
    }
}

struct CredentialRule {
    rule: SpanRule,
    is_credential: bool,
    added_after_3_7_5: bool,
}

fn private_key_patterns() -> &'static [SpanRule] {
    static RULES: OnceLock<Vec<SpanRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            SpanRule::new(
                r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----.*?-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----",
            ),
            // A block with no end line, once at least one key-body line
            // follows the header; the line end after it sits outside `secret`.
            SpanRule::new(
                r#"(?P<secret>-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----(?:(?:\r?\n|(?:\\r)?\\n)[ \t]*(?:(?:Proc-Type|DEK-Info|Version|Comment|Hash):[^\r\n\\]*)?)*?(?:(?:\r?\n|(?:\\r)?\\n)[ \t]*[A-Za-z0-9+/=]{16,}[ \t]*)+)(?:\r?(?m:$)|["'\\…]|\.\.\.)"#,
            ),
        ]
    })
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

fn credential_patterns() -> &'static [CredentialRule] {
    static RULES: OnceLock<Vec<CredentialRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            // GitHub tokens: left-unanchored like the server's rule, so a
            // token glued onto a word by a stripped control character (a
            // removed BEL, `…\x07ghp_…`) is still matched.
            CredentialRule {
                rule: SpanRule::new(r"(?:github_pat_[A-Za-z0-9_]{20,}|gh[pousr]_[A-Za-z0-9]{20,})"),
                is_credential: true,
                added_after_3_7_5: false,
            },
            // Short-term Amazon Bedrock API keys: `bedrock-api-key-` and a
            // base64 presigned URL.
            CredentialRule {
                rule: SpanRule::new(r"bedrock-api-key-[A-Za-z0-9+/=]{32,}(?:&Version=[0-9]+)?"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // GitLab documented token prefixes (excluding `glimt-` so word
            // slugs such as `bodo-glimt-…` survive), including GitLab 17.4+
            // dot-segmented routable tails (`<prefix>-<body>.01.<tail>`).
            CredentialRule {
                rule: SpanRule::new(
                    r"gl(?:pat|dt|rtr?|cbt|ptt|ft|agent|wt|oas|soat|ffct)-[0-9A-Za-z_\-]{20,}(?:\.[0-9A-Za-z_\-]+)*",
                ),
                is_credential: true,
                added_after_3_7_5: false,
            },
            // npm (`npm_` + 36+ base62) and PyPI (`pypi-AgE` + 50+ base64url
            // macaroon) publish tokens.
            CredentialRule {
                rule: SpanRule::new(r"npm_[A-Za-z0-9]{36,}"),
                is_credential: true,
                added_after_3_7_5: false,
            },
            CredentialRule {
                rule: SpanRule::new(r"pypi-AgE[A-Za-z0-9_\-]{50,}"),
                is_credential: true,
                added_after_3_7_5: false,
            },
            // AWS access-key IDs, anchored like the server's `aws_key` rule:
            // a boundary or a percent-encoded byte before the exact 20-char
            // shape. A letter removed from directly before `AKIA` stays
            // unmatched on purpose — redacting `AKIA` mid-word would destroy
            // ordinary uppercase text irreversibly.
            CredentialRule {
                rule: SpanRule::new(
                    r"(?:\b|%[0-9A-Fa-f]{2})(?P<secret>(?:AKIA|ASIA)[0-9A-Z]{16})\b",
                ),
                is_credential: true,
                added_after_3_7_5: false,
            },
            // Vendor `sk-` keys, anchored like the server's `api_key` rule: a
            // letter right before the prefix means it ends a word (`task-…`),
            // so only that may not start a match. A `\b` would also skip a key
            // glued to `_`, a digit, a CJK character or a percent escape.
            CredentialRule {
                rule: SpanRule::new(
                    r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>sk-[A-Za-z0-9_-]{16,})",
                ),
                is_credential: true,
                added_after_3_7_5: false,
            },
            // ai-memory's own keys: native `aim_`, web-session `ams_`, and
            // external mcp-auth `amk_`. Left-unanchored, like the server's
            // `ai_memory_key` rule: a 256-bit base64url tail after the prefix
            // makes a false positive negligible, so matching the prefix even
            // when a stripped control character or the visible tail of an ANSI
            // sequence glues a word onto it is safe and necessary.
            CredentialRule {
                rule: SpanRule::new(r"(?:aim|ams|amk)_[A-Za-z0-9_-]{40,}"),
                is_credential: true,
                added_after_3_7_5: false,
            },
            // Stripe secret and restricted keys, anchored like the `sk-`
            // rule so `task_live_…` stays intact.
            CredentialRule {
                rule: SpanRule::new(
                    r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>(?:sk|rk)_live_[A-Za-z0-9_\-]{16,})",
                ),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // Google / Gemini API keys (`AIza…` and the `AQ.Ab…` auth keys),
            // Google OAuth refresh tokens and Meta Graph API tokens.
            CredentialRule {
                rule: SpanRule::new(r"AIza[A-Za-z0-9_\-]{30,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"AQ\.Ab[A-Za-z0-9_\-]{30,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"1//[0-9A-Za-z_\-]{20,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"EAA[A-Za-z0-9]{20,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // Telegram bot tokens, in the issued `AA…` shape and the
            // length-anchored shape Telegram's docs publish.
            CredentialRule {
                rule: SpanRule::new(
                    r"\b\d{6,10}:(?:AA[A-Za-z0-9_\-]{30,}|[A-Za-z0-9_\-]{34,35})\b",
                ),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // GoHighLevel private integration tokens: `pit-` plus a UUID, so
            // `pit-stop-…` prose survives.
            CredentialRule {
                rule: SpanRule::new(
                    r"pit-[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}",
                ),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // Slack bot, user, admin, refresh and app-level tokens.
            CredentialRule {
                rule: SpanRule::new(r"xox[abprs]-[A-Za-z0-9\-]{10,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"xapp-[A-Za-z0-9\-]{10,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // JWTs, and dotless base64 JSON objects such as Cloudflare tunnel
            // tokens.
            CredentialRule {
                rule: SpanRule::new(
                    r"eyJ[A-Za-z0-9_\-]{16,}\.[A-Za-z0-9_\-]{16,}\.[A-Za-z0-9_\-]{16,}",
                ),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"eyJ[A-Za-z0-9_\-+/]{40,}={0,2}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // The next rules mirror the server's one for one; the reasons for
            // each shape are documented there.
            CredentialRule {
                rule: SpanRule::new(r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>hf_[A-Za-z0-9]{30,})"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"whsec_[A-Za-z0-9+/=]{24,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>(?:sk|rk)_test_[A-Za-z0-9]{16,})"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>SG\.[A-Za-z0-9_\-]{16,}\.[A-Za-z0-9_\-]{32,})"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>hv[sbr]\.[A-Za-z0-9_\-]{24,})"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"do[opr]_v1_[a-f0-9]{64}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"(?:^|[^A-Za-z]|%[0-9A-Fa-f]{2})(?P<secret>dapi[a-f0-9]{32}(?:-[0-9]+)?)"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"ya29\.(?:[A-Za-z0-9]{1,4}\.)*[A-Za-z0-9_\-]{20,}(?:\.+[A-Za-z0-9_\-]+)*"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"GOCSPX-[A-Za-z0-9_\-]{20,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"shp(?:at|ca|pa|ss|ua)_[0-9a-fA-F]{32}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"ATATT3[A-Za-z0-9_=\-]{20,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"AGE-SECRET-KEY-1[0-9A-Z]{40,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"(?:https?://)?hooks\.slack(?:-gov)?\.com/(?:services|workflows|triggers)/[A-Za-z0-9+/_\-]{20,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"(?:https?://)?(?:[a-z]+\.)?discord(?:app)?\.com/api/(?:v[0-9]+/)?webhooks/[0-9]{17,20}/[A-Za-z0-9_\-]{40,}"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r"(?i)[?&;](?:sig|signature|x-(?:amz|goog)-signature)=(?P<secret>[A-Za-z0-9%+/=_~\-]{24,})"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r#"[a-zA-Z][a-zA-Z0-9+\-.]*://:[^@\s/"'\\<>`${\[][^@\s/"'\\<>`]*@[^\s"'\\<>`]+"#),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(concat!(
                    r"\bcurl(?:\.exe)?\b(?:&[^\s|;&\\]|[^\r\n|;&\\]|\\[^nr\r\n]|\\\r?\n)*?\s(?:-[A-Za-z]*u[ \t]*|--user(?:=|[ \t]+))(?P<secret>",
                    r#""[^":\\<\[\r\n]*:(?:[^"\\\r\n$<{\[]|\\[^\r\n])(?:[^"\\\r\n]|\\.)*""#,
                    r"|'[^':<\[\r\n]*:[^'\r\n$<{\[][^'\r\n]*'",
                    r#"|[^\s"'\\:<\[|;&]*:(?:"(?:[^"\\\r\n$<{\[]|\\[^\r\n])(?:[^"\\\r\n]|\\.)*"|'[^'\r\n$<{\[][^'\r\n]*'|(?:[^\s"'\\|;&<>()`${\[/]|\\[^\sA-Za-z0-9"'\\])(?:[^\s"'\\|;&<>()`]|\\[^\sA-Za-z0-9"'\\])*))"#,
                )),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(concat!(
                    r#"(?:^|[\s"'`(\[])--(?:[a-z0-9]+-)*password(?:=|[ \t]+)(?P<secret>"#,
                    r#""(?:[^"\\\r\n$<{\[]|\\[^\r\n])(?:[^"\\\r\n]|\\.)*"|'[^'\r\n$<{\[][^'\r\n]*'"#,
                    r#"|(?:[0-9!@^]|[A-Za-z_][A-Za-z_.,:/?-]*(?:[0-9!@#%^*+=~]|\\[^\sA-Za-z0-9"'\\])|\\[^\sA-Za-z0-9"'\\])(?:[^\s"'\\|;&<>()`]|\\[^\sA-Za-z0-9"'\\])*)"#,
                )),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // Password and assignment rules, mirroring the server's.
            CredentialRule {
                rule: SpanRule::new(r#"(?i)(?:password|passwd|passphrase|pwd)(?:\\*"|')?[ \t]*(?:=>|[=:])[ \t]*\\*"(?P<secret>(?P<value>[^\s"\\\[\]{}$<%][^\s"\\]{0,6}|[^\s"\\\[\]{}$<%](?:[^"\\\r\n]|\\[^"\r\n])*?[ \t](?:[^"\\\r\n]|\\[^"\r\n])*?))\\*"(?:[ \t\r\n,;:)}\]&|\\.]|$)"#),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r#"(?i)(?:password|passwd|passphrase|pwd)(?:\\*"|')?[ \t]*(?:=>|[=:])[ \t]*'(?P<secret>(?P<value>[^\s'\\\[\]{}$<%][^\s'\\]{0,6}|[^\s'\\\[\]{}$<%][^'\\\r\n]*?[ \t][^'\\\r\n]*?))'(?:[ \t\r\n,;:)}\]&|\\.]|$)"#),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r#"(?i);[ \t]*(?:pwd|password)=(?P<secret>(?P<value>[^\s;"'\\][^;"'\\\r\n]*))"#),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // A whole `.netrc` entry, on one line or several.
            CredentialRule {
                rule: SpanRule::new(concat!(
                    netrc_host!(),
                    netrc_login!(),
                    netrc_gap!(),
                    "password",
                    netrc_gap!(),
                    "(?P<secret>(?P<value>",
                    netrc_password!(),
                    "))"
                )),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // The new password of an edited `.netrc` entry, after the removed line.
            CredentialRule {
                rule: SpanRule::new(concat!(
                    netrc_host!(),
                    netrc_login!(),
                    netrc_gap!(),
                    "password",
                    r"[ \t]+[^\r\n]+\r?\n\+[ \t]*password[ \t]+",
                    "(?P<secret>(?P<value>",
                    netrc_password!(),
                    "))"
                )),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // A `.netrc` entry with a bare host name, no `login`, or `default`. Prose reads
            // the same, so the password needs more than letters.
            CredentialRule {
                rule: SpanRule::new(concat!(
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
                )),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // npm's `_auth=` and Docker's `"auth"`: the base64 of `user:password`, with an
            // ASCII user name.
            CredentialRule {
                rule: SpanRule::new(concat!(
                    r#"(?:(?:^|[^A-Za-z0-9])(?i:_auth)(?:[ \t]*[=:][ \t]*|[ \t]+)(?:\\*"|')?|(?:\\*"|')_?auth(?:\\*"|')\s*(?:=>|:)\s*(?:\\*"|'))"#,
                    "(?P<secret>(?:",
                    base64_ascii!(),
                    "[A-Za-z0-9+/])*",
                    "(?:[I-Za-f][DTjz][o-r][A-Za-z0-9+/=]|[I-Za-f][A-HQ-Xg-nw-z0-3][AEIMQUYcgkosw048]6|",
                    base64_ascii!(),
                    r"[A-Za-z0-9+/]O[g-v][A-Za-z0-9+/][A-Za-z0-9+/=])",
                    r"(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}(?:==)?|[A-Za-z0-9+/]{3}=?)?)",
                    r"(?:[^A-Za-z0-9+/=]|$)",
                )),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(concat!(
                    r#"\b[A-Z][A-Z0-9_]*_(?:PASS|PWD)(?:(?:\\*"|')?[ \t]*(?:=>|=)|(?:\\*"|')[ \t]*:)[ \t]*(?P<secret>(?P<value>"#,
                    r#"\\*"[^"\\\r\n$<{\[](?:[^"\\\r\n]|\\[^\r\n]){5,}"#,
                    r"|'[^'\r\n$<{\[][^'\r\n]{5,}",
                    r#"|[^\s"'\\$<{\[=>,;][^\s"'\\]{5,}))"#,
                )),
                is_credential: true,
                added_after_3_7_5: true,
            },
            CredentialRule {
                rule: SpanRule::new(r#"(?i)(?:passphrase|pwd)(?:\\*"|')?[ \t]*(?:=>|[=:])[ \t]*(?P<secret>(?P<value>(?:[0-9!@^]|[A-Za-z_][A-Za-z_.,:/?-]*[0-9!@#%^*+=~])[^\s"'\\|;&<>()`]*))"#),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // URL-embedded credentials: `scheme://user:pass@host`.
            CredentialRule {
                rule: SpanRule::new(r"[a-zA-Z][a-zA-Z0-9+\-.]*://[^:/\s]+:[^@\s]+@[^\s]+"),
                is_credential: true,
                added_after_3_7_5: true,
            },
            // Bearer tokens: keep `Bearer ` outside `secret` so merged spans
            // emit `Bearer [REDACTED CREDENTIAL]` when overlapping a typed key
            // and `Bearer [REDACTED]` otherwise.
            CredentialRule {
                rule: SpanRule::new(r"(?i)\bbearer\s+(?P<secret>[A-Za-z0-9._~+/=-]{8,})"),
                is_credential: false,
                added_after_3_7_5: false,
            },
        ]
    })
}

fn key_value_pattern(rules: RuleSet) -> &'static Regex {
    if rules == RuleSet::V3_7_5 {
        static RULE_V3_7_5: OnceLock<Regex> = OnceLock::new();
        return RULE_V3_7_5.get_or_init(|| {
            Regex::new(
                r#"(?i)\b(secret_key_base|secret[_-]?key|api[_-]?key|access[_-]?token|auth[_-]?token|token|secret|password)\b((?:\\*"|')?\s*(?:=>|[:=])\s*)(?P<value>\\*"[^"\\\r\n]{6,}\\*"|'[^'\r\n]{6,}'|(?:\[REDACTED(?: CREDENTIAL| PRIVATE KEY)?\]|[^\s,;])+)"#,
            )
            .unwrap()
        });
    }
    static RULE: OnceLock<Regex> = OnceLock::new();
    RULE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b((?-i:[A-Z][A-Z0-9_]*_(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIALS?|KEY_ID|PASSPHRASE|PEPPER|SALT))|[a-z][a-z0-9_]*_(?:token|secret|password|passwd|credentials?)|secret_key_base|secret[_-]?key|api[_-]?key|access[_-]?token|auth[_-]?token|token|secret|password|(?P<auth>[A-Za-z0-9_-]*(?:authentication|authorization|credentials?|password|passwd|apikey|accountkey|authtoken|[a-z0-9]*(?:api|auth|access|secret|security|private|session|refresh|client|consumer|subscription|app|bearer)-?(?:key|token|secret))))\b((?:\\*"|')?\s*(?:=>|[:=])\s*(?:(?:basic|bearer|digest|token|apikey)\s+)?)(?P<value>\\*"[^"\\\r\n]{6,}\\*"|'[^'\r\n]{6,}'|(?:\[REDACTED(?: CREDENTIAL| PRIVATE KEY)?\]|[^\s,;])+)"#,
        )
        .unwrap()
    })
}

#[cfg(test)]
mod boundary_tests {
    use super::*;

    /// A value ending in a multi-byte character after a removed control or
    /// escape maps back onto whole characters: no panic, value redacted.
    #[test]
    fn a_multibyte_value_end_after_a_removed_character_maps_back_whole() {
        for (input, secret) in [
            ("ok\x1b[0mpassword=correcthorseé", "correcthorse"),
            ("build\x1b[0m DB_PASS=zzzzzzzzü", "zzzzzzzz"),
            ("a\x1b[32mtoken=abcdefgh1234ç", "abcdefgh1234"),
            ("a\x07PASSWORD=abcdefghé", "abcdefgh"),
        ] {
            let out = sanitize_external_text(input);
            assert!(!out.contains(secret), "{input:?} -> {out:?}");
        }
        // Fuzz: multi-byte characters around escapes and credential shapes.
        let pieces = [
            "\x1b[0m",
            "\x1b[32m",
            "\x07",
            "\x1b",
            "é",
            "ü",
            "ç",
            "日本",
            " ",
            "password=",
            "DB_PASS=",
            "token=",
            "abcdefgh",
            "1234",
            "AKIAQ7ZXW3YV5TU2RS9P",
        ];
        let mut next = xorshift(0x3346_3321);
        for _ in 0..20_000 {
            let len = (next() % 12) as usize + 1;
            let input: String = (0..len)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            let _ = sanitize_external_text(&input);
        }
    }

    fn xorshift(mut seed: u64) -> impl FnMut() -> u64 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        }
    }

    /// The key/value boundary pass skips starts whose outcome an earlier
    /// attempt in the same run already decided. Trying every boundary instead
    /// must find exactly the same spans.
    #[test]
    fn key_value_boundary_skips_change_no_span() {
        let pieces = [
            "a", "A", "K", "_", "-", "KEY", "_KEY", "token", "API", "password", "\u{7}", "\u{7}",
            "=", ": ", "\"", "abcdefgh", "abc", " ", "9",
        ];
        let mut next = xorshift(0x9e37_79b9_7f4a_7c15);
        let anchored = anchored_key_value_pattern();
        for _ in 0..3000 {
            let len = 1 + (next() % 60) as usize;
            let input: String = (0..len)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            let (text, boundaries) =
                strip_controls(&input, RuleSet::Current, EscapeMode::Whole, None);
            let mut want = Vec::new();
            let mut idx = 0;
            while idx < boundaries.len() {
                let b = boundaries[idx];
                idx += 1;
                let Some(caps) = anchored.captures(&text[b..]) else {
                    continue;
                };
                let Some(value) = caps.name("value") else {
                    continue;
                };
                let floor = if caps.name("auth").is_some() { 8 } else { 6 };
                if value.as_str().chars().count() < floor {
                    continue;
                }
                want.push((b + value.start(), b + value.end()));
                let skip_to = b + caps.get(0).map_or(0, |m| m.end());
                while idx < boundaries.len() && boundaries[idx] < skip_to {
                    idx += 1;
                }
            }
            assert_eq!(
                boundary_key_value_spans(&text, &boundaries),
                want,
                "{input:?}"
            );
        }
    }

    /// The same for the `*_PASS`/`*_PWD` rule's uppercase-run skip, including
    /// the `PWD` placeholder case.
    #[test]
    fn upper_run_boundary_skips_change_no_span() {
        let pieces = [
            "A", "B", "PWD", "_", "_PASS", "_PWD", "9", "\u{7}", "\u{7}", "=", "/srv/x",
            "hunter22", "x", " ",
        ];
        let index = credential_patterns()
            .iter()
            .position(|rule| {
                boundary_kind(rule.rule.regex.as_str()) == Some(BoundaryKind::UpperRun)
            })
            .expect("the *_PASS rule");
        let rule = &credential_patterns()[index];
        let anchored = &anchored_credential_patterns()[index]
            .as_ref()
            .expect("anchored")
            .1;
        let mut next = xorshift(0x2545_f491_4f6c_dd1d);
        for _ in 0..3000 {
            let len = 1 + (next() % 40) as usize;
            let input: String = (0..len)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            let (text, boundaries) =
                strip_controls(&input, RuleSet::Current, EscapeMode::Whole, None);
            let mut want = Vec::new();
            let mut idx = 0;
            while idx < boundaries.len() {
                let b = boundaries[idx];
                idx += 1;
                if let Some((start, end, whole_end)) = anchored_match(anchored, &text[b..], true) {
                    want.push((b + start, b + end));
                    while idx < boundaries.len() && boundaries[idx] < b + whole_end {
                        idx += 1;
                    }
                }
            }
            assert_eq!(
                boundary_rule_spans(&text, &boundaries, rule),
                want,
                "{input:?}"
            );
        }
    }
}
