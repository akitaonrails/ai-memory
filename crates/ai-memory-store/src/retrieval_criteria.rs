//! Per-project retrieval criteria (#2038).
//!
//! A project can carry retrieval defaults forwarded from the nearest
//! `.ai-memory.toml` `[retrieval]` section and persisted on its `projects`
//! row, so `memory_query` need not repeat the argument on every call. A field
//! left `None` inherits: the project defers to the global `[retrieval]`
//! default, then to the built-in. The MCP query path resolves the effective
//! value per field under `call argument → project → global → built-in`.
//!
//! This mirrors the `[profile]` per-project flags ([`crate::profile`]): the
//! value is forwarded on the hook query string and written to a `projects`
//! column, read back here, and the row is shared across every session and
//! operator in the project (invariant #16 — a per-project setting, never a
//! per-author read filter).

use ai_memory_core::{ProjectId, WorkspaceId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::StoreResult;
use crate::scope::ScopeName;

/// Upper bound on scopes searched in a single `memory_query` call or declared
/// in a repository's `[recall] extra_scopes` marker setting (#2696).
pub const MAX_QUERY_SCOPES: usize = 25;

/// Upper bound on each `workspace` or `project` component inside `[recall]
/// extra_scopes`.
const MAX_EXTRA_SCOPE_NAME_BYTES: usize = 128;

/// Upper bound on a persisted or per-call result limit, matching the clamp the
/// MCP `memory_query` path already applies to an explicit `limit`.
pub const MAX_RESULT_LIMIT: u32 = 100;

/// A project's persisted retrieval criteria. `None` inherits the global
/// default; see the module docs for the precedence chain.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RetrievalCriteria {
    /// Default number of hits `memory_query` returns for this project when a
    /// call gives no explicit `limit`. Stored `1..=MAX_RESULT_LIMIT`; `None`
    /// inherits the global `[retrieval] default_result_limit`.
    pub default_result_limit: Option<u32>,
    /// Lowest calibrated reranker relevance a `memory_query` hit may have for
    /// this project when a call gives no explicit `min_relevance`; hits below
    /// it are excluded before the count limit applies. Stored `0.0..=1.0`;
    /// `None` inherits the global `[retrieval] min_relevance`, then no floor.
    /// The threshold keys off the reranker's calibrated score only, so a query
    /// with no reranker configured rejects a `min_relevance` rather than
    /// applying it to the uncalibrated RRF rank.
    pub min_relevance: Option<f32>,
}

impl RetrievalCriteria {
    /// Whether every field is unset, so nothing needs to be persisted. A
    /// marker that declares no retrieval criteria leaves the row untouched.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.default_result_limit.is_none() && self.min_relevance.is_none()
    }
}

/// Persist `criteria` on `project_id`. The session-start path calls this only
/// when a forwarded value differs from the stored one; the NULL-safe `IS NOT`
/// guard keeps a racing duplicate write a no-op. A `None` field clears the
/// column back to "inherit".
pub(crate) fn set_project_retrieval_criteria(
    conn: &Connection,
    project_id: ProjectId,
    criteria: RetrievalCriteria,
) -> StoreResult<()> {
    conn.execute(
        "UPDATE projects SET default_result_limit = ?2, min_relevance = ?3 \
         WHERE id = ?1 \
           AND (default_result_limit IS NOT ?2 OR min_relevance IS NOT ?3)",
        params![
            project_id.as_bytes(),
            criteria.default_result_limit.map(i64::from),
            criteria.min_relevance.map(f64::from),
        ],
    )?;
    Ok(())
}

/// The stored criteria of a project; all-inherit for an unknown project. A
/// stored value outside its valid range (not reachable through the forwarding
/// path or the `CHECK` constraint) is read as "inherit" rather than trusted.
pub(crate) fn project_retrieval_criteria(
    conn: &Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
) -> StoreResult<RetrievalCriteria> {
    let stored: Option<(Option<i64>, Option<f64>)> = conn
        .query_row(
            "SELECT default_result_limit, min_relevance FROM projects \
             WHERE id = ?1 AND workspace_id = ?2",
            params![project_id.as_bytes(), workspace_id.as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (default_result_limit, min_relevance) = match stored {
        Some((limit, relevance)) => (
            limit.and_then(sanitize_stored_limit),
            relevance.and_then(sanitize_stored_min_relevance),
        ),
        None => (None, None),
    };
    Ok(RetrievalCriteria {
        default_result_limit,
        min_relevance,
    })
}

/// A stored limit is trusted only inside `1..=MAX_RESULT_LIMIT`; anything else
/// (a hand-edited DB row that slipped past the `CHECK`) inherits.
fn sanitize_stored_limit(raw: i64) -> Option<u32> {
    u32::try_from(raw)
        .ok()
        .filter(|&v| (1..=MAX_RESULT_LIMIT).contains(&v))
}

/// A stored threshold is trusted only inside `0.0..=1.0` and finite; anything
/// else (a hand-edited DB row past the `CHECK`, or a stray NaN) inherits.
fn sanitize_stored_min_relevance(raw: f64) -> Option<f32> {
    (raw.is_finite() && (0.0..=1.0).contains(&raw)).then_some(raw as f32)
}

fn is_valid_extra_scope_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_EXTRA_SCOPE_NAME_BYTES
        && !value
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ',' | '"' | '\'' | '[' | ']' | '#') || c.is_control())
}

/// A `[recall] extra_scopes` marker value split into valid scopes plus a count
/// of the entries that were dropped (#2696).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedExtraScopes {
    /// Valid `workspace/project` entries, deduplicated in declaration order and
    /// capped at [`MAX_QUERY_SCOPES`].
    pub scopes: Vec<ScopeName>,
    /// Entries left out: malformed ones and any past the cap. Duplicates and
    /// empty entries (a trailing comma) are not counted.
    pub dropped: usize,
}

/// Parse a comma-separated `[recall] extra_scopes` marker string (#2696).
///
/// Each entry is `workspace/project`; a project name may contain inner
/// spaces. A malformed entry (no slash, an empty side, a quote, bracket,
/// backslash or `#`, a second slash) is dropped and counted
/// on its own rather than discarding the whole list, and entries past
/// [`MAX_QUERY_SCOPES`] are dropped too. Whether a name exists, or whether the
/// caller may read it, is decided later at query time, never here.
#[must_use]
pub fn parse_extra_scopes(raw: &str) -> ParsedExtraScopes {
    let mut seen = std::collections::HashSet::new();
    let mut parsed = ParsedExtraScopes::default();
    for part in raw.split(',') {
        let entry = part.trim();
        if entry.is_empty() {
            continue;
        }
        let scope = entry.split_once('/').and_then(|(ws, proj)| {
            let (ws, proj) = (ws.trim(), proj.trim());
            (is_valid_extra_scope_component(ws) && is_valid_extra_scope_component(proj))
                .then(|| ScopeName::new(ws, proj))
        });
        match scope {
            Some(scope) if seen.contains(&scope) => {}
            Some(scope) if parsed.scopes.len() < MAX_QUERY_SCOPES => {
                seen.insert(scope.clone());
                parsed.scopes.push(scope);
            }
            _ => parsed.dropped += 1,
        }
    }
    parsed
}

/// Canonical comma-separated `workspace/project` storage representation for
/// `projects.extra_scopes`, or `None` (`NULL`) when `scopes` is empty.
#[must_use]
pub(crate) fn format_extra_scopes(scopes: &[ScopeName]) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    let mut parts = Vec::new();
    for scope in scopes {
        let ws = scope.workspace.trim();
        let proj = scope.project.trim();
        if !is_valid_extra_scope_component(ws) || !is_valid_extra_scope_component(proj) {
            continue;
        }
        let normalized = ScopeName::new(ws, proj);
        if seen.insert(normalized) && parts.len() < MAX_QUERY_SCOPES {
            parts.push(format!("{ws}/{proj}"));
        }
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

/// Persist `scopes` on `project_id` (`NULL` when empty). No-op when the stored
/// canonical representation already matches.
pub(crate) fn set_project_extra_scopes(
    conn: &Connection,
    project_id: ProjectId,
    scopes: &[ScopeName],
) -> StoreResult<()> {
    let formatted = format_extra_scopes(scopes);
    conn.execute(
        "UPDATE projects SET extra_scopes = ?2 \
         WHERE id = ?1 AND extra_scopes IS NOT ?2",
        params![project_id.as_bytes(), formatted.as_deref()],
    )?;
    Ok(())
}

/// Read the stored `[recall] extra_scopes` list for `(workspace_id, project_id)`.
/// Returns an empty list when `NULL`, unknown, or hand-edited to invalid syntax.
pub(crate) fn project_extra_scopes(
    conn: &Connection,
    workspace_id: WorkspaceId,
    project_id: ProjectId,
) -> StoreResult<Vec<ScopeName>> {
    let stored: Option<Option<String>> = conn
        .query_row(
            "SELECT extra_scopes FROM projects WHERE id = ?1 AND workspace_id = ?2",
            params![project_id.as_bytes(), workspace_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(stored
        .flatten()
        .map(|raw| parse_extra_scopes(&raw).scopes)
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_QUERY_SCOPES, MAX_RESULT_LIMIT, ParsedExtraScopes, ScopeName, format_extra_scopes,
        parse_extra_scopes, sanitize_stored_limit, sanitize_stored_min_relevance,
    };

    #[test]
    fn sanitize_rejects_out_of_range_and_keeps_edges() {
        assert_eq!(sanitize_stored_limit(1), Some(1));
        assert_eq!(
            sanitize_stored_limit(i64::from(MAX_RESULT_LIMIT)),
            Some(MAX_RESULT_LIMIT)
        );
        // Values the `CHECK` constraint would reject, read defensively as
        // "inherit" rather than trusted: zero, over the cap, and negatives.
        assert_eq!(sanitize_stored_limit(0), None);
        assert_eq!(sanitize_stored_limit(i64::from(MAX_RESULT_LIMIT) + 1), None);
        assert_eq!(sanitize_stored_limit(-5), None);
    }

    #[test]
    fn sanitize_min_relevance_rejects_out_of_range_and_keeps_edges() {
        assert_eq!(sanitize_stored_min_relevance(0.0), Some(0.0));
        assert_eq!(sanitize_stored_min_relevance(1.0), Some(1.0));
        assert_eq!(sanitize_stored_min_relevance(0.5), Some(0.5));
        // Past the `CHECK` or otherwise nonsensical: read as "inherit".
        assert_eq!(sanitize_stored_min_relevance(-0.1), None);
        assert_eq!(sanitize_stored_min_relevance(1.1), None);
        assert_eq!(sanitize_stored_min_relevance(f64::NAN), None);
        assert_eq!(sanitize_stored_min_relevance(f64::INFINITY), None);
    }

    #[test]
    fn parse_extra_scopes_drops_bad_entries_deduplicates_and_caps() {
        let parsed = |raw: &str| parse_extra_scopes(raw);
        assert_eq!(parsed(""), ParsedExtraScopes::default());
        assert_eq!(parsed("  , ,"), ParsedExtraScopes::default());
        assert_eq!(
            parsed(
                " default/org-context , default / other-shared , default/org-context, acme/my repo"
            ),
            ParsedExtraScopes {
                scopes: vec![
                    ScopeName::new("default", "org-context"),
                    ScopeName::new("default", "other-shared"),
                    ScopeName::new("acme", "my repo"),
                ],
                dropped: 0,
            }
        );
        for bad in [
            "no-slash",
            "/missing-ws",
            "missing-proj/",
            "too/many/slashes",
            "default/back\\slash",
            "[\"default/a\"",
            "'default/a'",
        ] {
            let got = parsed(&format!("default/ok, {bad}"));
            assert_eq!(
                got.scopes,
                vec![ScopeName::new("default", "ok")],
                "{bad} must be dropped without discarding the valid entry"
            );
            assert_eq!(got.dropped, 1, "{bad} must be counted as dropped");
        }

        let many = (0..30)
            .map(|i| format!("default/shared-{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let capped = parsed(&many);
        assert_eq!(capped.scopes.len(), MAX_QUERY_SCOPES);
        assert_eq!(capped.dropped, 5);
        assert_eq!(capped.scopes[0], ScopeName::new("default", "shared-0"));
        assert_eq!(capped.scopes[24], ScopeName::new("default", "shared-24"));
        assert_eq!(format_extra_scopes(&[]), None);
        assert_eq!(
            format_extra_scopes(&[
                ScopeName::new("default", "org-context"),
                ScopeName::new("acme", "platform"),
            ])
            .as_deref(),
            Some("default/org-context,acme/platform")
        );
    }
}
