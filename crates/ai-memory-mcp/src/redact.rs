//! `POST /admin/redact` — re-apply the current sanitizer to text already
//! stored (#3279, `docs/design-redact-stored.md`).
//!
//! A preview by default: it reports where the current rules would redact
//! something, by table and location, and writes nothing. With `confirm` it
//! rewrites raw history in writer batches, live pages through the wiki (the
//! file is their source of truth), and page history in place. The report
//! never carries the matched text.
//!
//! The route is under `/admin/*`, so a multi-user server lets only root
//! reach it; `allow_text` is gated again by
//! [`ai_memory_core::Capability::RedactionExemption`], as on `write-page`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ai_memory_core::{PagePath, ProjectId, Sanitizer, Tier, WorkspaceId};
use ai_memory_store::{
    PagePrecondition, REDACT_BATCH_ROWS, RedactBatch, RedactBatchOutcome, RedactHit, RedactTable,
    StoreResult,
};
use ai_memory_wiki::{AdmissionContext, AdmissionOp, ConditionalWrite, Wiki, WritePageRequest};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::admin::{
    AdminState, authz_status, checkpoint_or_warn, internal_err, is_missing_wiki_file,
    lookup_ws_proj_no_create, skip_webhooks_for_admin_request,
};

/// Locations returned in one report. The counts stay exact past it.
const MAX_LOCATIONS: usize = 500;

/// What a rescrub run cannot reach yet. Stated in every report so a clean
/// result is never read as "the value is gone everywhere".
const NOT_COVERED: &[&str] = &[
    "wiki git history (old commits keep the old text)",
    "wiki files without an index row: hook event ledgers (log-YYYY-MM.md), raw/workstreams/, pending proposal sidecars",
    "auto_improve_proposals, profile_candidates, audit_log, session display names",
    "free pages and WAL of the database file until `ai-memory compact --confirm`",
    "backups, client spools and logs",
];

/// JSON request body for `POST /admin/redact`.
#[derive(Deserialize)]
pub(crate) struct RedactRequest {
    /// Only `"rescrub"`: re-apply the current sanitizer.
    #[serde(default)]
    mode: Option<String>,
    /// Workspace name; together with `project`, or neither for every project.
    #[serde(default)]
    workspace: Option<String>,
    /// Project name; together with `workspace`.
    #[serde(default)]
    project: Option<String>,
    /// Reviewed text to keep, like `[sanitize].allowlist`, for this run.
    #[serde(default)]
    allow_text: Vec<String>,
    /// Mandatory for a run that writes: redaction cannot be undone.
    #[serde(default)]
    confirm: bool,
    /// Report without writing. Always wins over `confirm`.
    #[serde(default)]
    dry_run: bool,
}

/// One store's totals.
#[derive(Debug, Serialize)]
pub(crate) struct RedactTableReport {
    table: &'static str,
    rows_scanned: u64,
    rows_redacted: u64,
    redactions: u64,
}

/// One redaction kind and how many were (or would be) added.
#[derive(Debug, Serialize)]
pub(crate) struct RedactKind {
    kind: String,
    count: u64,
}

/// Where matches were found. Ids and paths only, never text.
#[derive(Debug, Serialize)]
pub(crate) struct RedactLocation {
    table: &'static str,
    workspace: String,
    project: String,
    record: String,
    rows: u64,
    redactions: u64,
}

/// A live page the run could not rewrite.
#[derive(Debug, Serialize)]
pub(crate) struct RedactPageFailure {
    workspace: String,
    project: String,
    path: String,
    reason: &'static str,
}

/// Wire-format report of `POST /admin/redact`.
#[derive(Debug, Serialize)]
pub(crate) struct RedactReport {
    mode: &'static str,
    dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    tables: Vec<RedactTableReport>,
    pages_rewritten: u64,
    page_failures: Vec<RedactPageFailure>,
    kinds: Vec<RedactKind>,
    locations: Vec<RedactLocation>,
    locations_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint: Option<String>,
    not_covered: &'static [&'static str],
}

type HandlerError = (StatusCode, Json<serde_json::Value>);

fn bad_request(message: &str) -> HandlerError {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message })),
    )
}

/// Walk one store to the end: through the writer when `apply`, otherwise on
/// the reader pool. Each writer batch is its own transaction.
async fn walk(
    state: &AdminState,
    table: RedactTable,
    scope: Option<(WorkspaceId, ProjectId)>,
    sanitizer: &Sanitizer,
    apply: bool,
) -> StoreResult<RedactBatchOutcome> {
    let mut total = RedactBatchOutcome::default();
    let mut after = None;
    loop {
        let batch = RedactBatch {
            table,
            scope,
            after,
            limit: REDACT_BATCH_ROWS,
        };
        let out = if apply {
            state
                .writer
                .redact_stored_batch(batch, sanitizer.clone())
                .await?
        } else {
            state
                .reader
                .redact_stored_preview(batch, sanitizer.clone())
                .await?
        };
        total.rows_scanned += out.rows_scanned;
        total.rows_redacted += out.rows_redacted;
        for (kind, n) in out.kinds {
            *total.kinds.entry(kind).or_insert(0) += n;
        }
        total.hits.extend(out.hits);
        match out.next_after {
            Some(next) => after = Some(next),
            None => return Ok(total),
        }
    }
}

/// `(workspace name, project name)` by project id, for the report.
async fn scope_names(state: &AdminState) -> StoreResult<HashMap<ProjectId, (String, String)>> {
    state
        .reader
        .with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT p.id, w.name, p.name FROM projects p \
                 JOIN workspaces w ON w.id = p.workspace_id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            let mut out = HashMap::new();
            for row in rows {
                let (id, ws, proj) = row?;
                out.insert(ProjectId::from_slice(&id)?, (ws, proj));
            }
            Ok(out)
        })
        .await
}

/// Rewrite one live page from its file through the wiki, conditional on the
/// version the scan saw still being the latest.
async fn rewrite_live_page(
    wiki: &Wiki,
    hit: &RedactHit,
    actor: &ai_memory_core::ActorContext,
    admission_ctx: Option<AdmissionContext>,
) -> Result<(), &'static str> {
    let Some(page_id) = hit.page_id else {
        return Err("no_version");
    };
    let path = PagePath::new(hit.record.clone()).map_err(|_| "invalid_path")?;
    let md = match wiki
        .read_page_async(hit.workspace_id, hit.project_id, &path)
        .await
    {
        Ok(md) => md,
        Err(e) if is_missing_wiki_file(&e) => return Err("file_missing"),
        Err(e) => {
            warn!(error = %e, path = %path, "redact: page file unreadable");
            return Err("file_unreadable");
        }
    };
    let tier = md
        .frontmatter
        .get("tier")
        .and_then(serde_json::Value::as_str)
        .and_then(|t| t.parse::<Tier>().ok())
        .unwrap_or(Tier::Semantic);
    let pinned = md
        .frontmatter
        .get("pinned")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let request = WritePageRequest {
        workspace_id: hit.workspace_id,
        project_id: hit.project_id,
        path: path.clone(),
        frontmatter: md.frontmatter,
        body: md.body,
        tier,
        pinned,
        title: None,
        admission_ctx,
        author_id: None,
        evidence: Vec::new(),
        actor: actor.clone(),
        // Inherit the version's trust class: a redaction is not authorship.
        trust_class: None,
    };
    match wiki
        .write_page_if(request, PagePrecondition::Latest(page_id))
        .await
    {
        Ok(ConditionalWrite::Written(_)) => Ok(()),
        Ok(ConditionalWrite::Mismatch { .. }) => Err("changed_concurrently"),
        Err(e) => {
            warn!(error = %e, path = %path, "redact: page rewrite failed");
            Err("write_failed")
        }
    }
}

/// `POST /admin/redact` — find, and with `confirm` redact, stored text the
/// current sanitizer matches.
pub(crate) async fn handle_redact(
    State(state): State<Arc<AdminState>>,
    actor_ext: Option<axum::Extension<ai_memory_core::ActorContext>>,
    level_ext: Option<axum::Extension<ai_memory_core::AuthLevel>>,
    headers: HeaderMap,
    Json(req): Json<RedactRequest>,
) -> Result<Json<RedactReport>, HandlerError> {
    if req.mode.as_deref() != Some("rescrub") {
        return Err(bad_request(
            "redact needs mode: \"rescrub\" (re-apply the current sanitizer to stored text)",
        ));
    }
    // `dry_run` always wins, as on purge-project and reclaim-ledger-versions:
    // a preview request can never become a write.
    let apply = !req.dry_run;
    if apply && !req.confirm {
        return Err(bad_request(
            "redact rewrites stored text and cannot be undone; run it without \
             --confirm first to see what it would change, then pass confirm: true",
        ));
    }
    if !req.allow_text.is_empty() {
        let level = level_ext
            .as_ref()
            .map(|axum::Extension(level)| *level)
            .unwrap_or(ai_memory_core::AuthLevel::Anonymous);
        level
            .authorize(ai_memory_core::Capability::RedactionExemption, true)
            .map_err(|e| {
                (
                    authz_status(e),
                    Json(serde_json::json!({ "error": e.message() })),
                )
            })?;
    }
    let trimmed = |v: &Option<String>| {
        v.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let (workspace, project) = (trimmed(&req.workspace), trimmed(&req.project));
    let scope = match (&workspace, &project) {
        (Some(ws), Some(proj)) => Some(lookup_ws_proj_no_create(&state, ws, proj).await?),
        (None, None) if req.workspace.is_none() && req.project.is_none() => None,
        _ => {
            return Err(bad_request(
                "workspace and project go together: name both for one project, \
                 or neither for every project",
            ));
        }
    };

    // Raw `allow_text` entries are never logged.
    let exempt_wiki;
    let wiki = if req.allow_text.is_empty() {
        &state.wiki
    } else {
        let allow_text = ai_memory_core::validate_allow_text(&req.allow_text).map_err(|err| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": err.message() })),
            )
        })?;
        let sanitizer = state.wiki.sanitizer().with_extra_allowlist(&allow_text);
        exempt_wiki = state.wiki.clone().with_sanitizer(sanitizer);
        &exempt_wiki
    };
    let sanitizer = wiki.sanitizer().clone();
    let store_err = |e: ai_memory_store::StoreError| internal_err(e.to_string());

    let mut tables = Vec::new();
    let mut kinds: BTreeMap<String, u64> = BTreeMap::new();
    let mut hits: Vec<RedactHit> = Vec::new();
    let mut record =
        |table: RedactTable, out: RedactBatchOutcome, tables: &mut Vec<_>, hits: &mut Vec<_>| {
            let redactions = out.kinds.values().sum();
            for (kind, n) in out.kinds {
                *kinds.entry(kind).or_insert(0) += n;
            }
            tables.push(RedactTableReport {
                table: table.as_str(),
                rows_scanned: out.rows_scanned,
                rows_redacted: out.rows_redacted,
                redactions,
            });
            hits.extend(out.hits);
        };

    // Raw history first, so a consolidation running meanwhile cannot
    // rebuild a page from text that still holds the value.
    for table in RedactTable::RAW_HISTORY {
        let out = walk(&state, table, scope, &sanitizer, apply)
            .await
            .map_err(store_err)?;
        record(table, out, &mut tables, &mut hits);
    }

    // Live pages: scanned on the reader, rewritten through the wiki.
    let live = walk(&state, RedactTable::LivePages, scope, &sanitizer, false)
        .await
        .map_err(store_err)?;
    let live_hits = live.hits.clone();
    record(RedactTable::LivePages, live, &mut tables, &mut hits);

    let names = scope_names(&state).await.map_err(store_err)?;
    let name_of = |proj: ProjectId| {
        names
            .get(&proj)
            .cloned()
            .unwrap_or_else(|| ("?".to_string(), proj.to_string()))
    };

    let mut pages_rewritten = 0;
    let mut page_failures = Vec::new();
    let mut checkpoint = None;
    if apply {
        let actor = actor_ext
            .map(|axum::Extension(actor)| actor)
            .unwrap_or_else(ai_memory_core::ActorContext::anonymous);
        let skip_webhooks = skip_webhooks_for_admin_request(level_ext, &headers);
        for hit in &live_hits {
            let admission_ctx = Some(AdmissionContext {
                op: AdmissionOp::WritePage,
                skip_webhooks: skip_webhooks.clone(),
                ..AdmissionContext::default()
            });
            match rewrite_live_page(wiki, hit, &actor, admission_ctx).await {
                Ok(()) => pages_rewritten += 1,
                Err(reason) => {
                    let (ws, proj) = name_of(hit.project_id);
                    page_failures.push(RedactPageFailure {
                        workspace: ws,
                        project: proj,
                        path: hit.record.clone(),
                        reason,
                    });
                }
            }
        }
        if pages_rewritten > 0 {
            checkpoint = checkpoint_or_warn(
                &state.wiki,
                format!("redact --rescrub: {pages_rewritten} page(s)"),
            )
            .await;
        }
    }

    // Last: the versions the live rewrites just superseded are history now.
    let history = walk(&state, RedactTable::PageHistory, scope, &sanitizer, apply)
        .await
        .map_err(store_err)?;
    record(RedactTable::PageHistory, history, &mut tables, &mut hits);

    // A record that spans batches arrives once per batch; report it once.
    let mut merged: BTreeMap<(RedactTable, String, String), RedactHit> = BTreeMap::new();
    for hit in hits {
        merged
            .entry((hit.table, hit.project_id.to_string(), hit.record.clone()))
            .and_modify(|seen| {
                seen.rows += hit.rows;
                seen.redactions += hit.redactions;
            })
            .or_insert(hit);
    }
    let locations_truncated = merged.len() > MAX_LOCATIONS;
    let locations = merged
        .into_values()
        .take(MAX_LOCATIONS)
        .map(|hit| {
            let (ws, proj) = name_of(hit.project_id);
            RedactLocation {
                table: hit.table.as_str(),
                workspace: ws,
                project: proj,
                record: hit.record,
                rows: hit.rows,
                redactions: hit.redactions,
            }
        })
        .collect();

    Ok(Json(RedactReport {
        mode: "rescrub",
        dry_run: !apply,
        workspace,
        project,
        tables,
        pages_rewritten,
        page_failures,
        kinds: kinds
            .into_iter()
            .map(|(kind, count)| RedactKind { kind, count })
            .collect(),
        locations,
        locations_truncated,
        checkpoint,
        not_covered: NOT_COVERED,
    }))
}
