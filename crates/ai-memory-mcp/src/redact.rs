//! `POST /admin/redact` — re-apply the current sanitizer to text already
//! stored (#3279, `docs/design-redact-stored.md`).
//!
//! A preview by default: it reports where the current rules (plus, with
//! `value`, one exact value) would redact something, by table and location,
//! and writes nothing. With `confirm` it rewrites raw history in writer
//! batches, pending proposal sidecars and live pages through the wiki (the
//! file is their source of truth), page history in place, and hook event
//! ledgers line by line. It then scans everything again and reports what is
//! left, together with the copies it cannot rewrite: the wiki's git history
//! and the raw managed-run transcript segments, which are only scanned. The
//! report never carries matched text or the value.
//!
//! The route is under `/admin/*`, so a multi-user server lets only root
//! reach it; `allow_text` is gated again by
//! [`ai_memory_core::Capability::RedactionExemption`], as on `write-page`,
//! and `value` by [`ai_memory_core::Capability::LiteralRedaction`] on every
//! install.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};
use std::sync::Arc;

use ai_memory_core::{PagePath, ProjectId, Sanitizer, Tier, WorkspaceId, WorkstreamId};
use ai_memory_store::{
    PagePrecondition, REDACT_BATCH_ROWS, RedactBatch, RedactBatchOutcome, RedactHit,
    RedactNameMatch, RedactTable, StoreResult,
};
use ai_memory_wiki::{AdmissionContext, AdmissionOp, ConditionalWrite, Wiki, WritePageRequest};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::admin::{
    AdminState, CompactReport, authz_status, checkpoint_or_warn, internal_err,
    is_missing_wiki_file, lookup_ws_proj_no_create, skip_webhooks_for_admin_request,
    spawn_compaction,
};

/// Locations returned in one report. The counts stay exact past it.
const MAX_LOCATIONS: usize = 500;

/// Commits the git history scan walks before it gives up and says so.
const HISTORY_SCAN_COMMITS: usize = 100_000;

/// Copies no server can see, stated in every report so a clean result is
/// never read as "the value is gone everywhere".
const NOT_COVERED: &[&str] = &[
    "backups and restored copies of the data directory",
    "hook client spools and server or client log files",
    "anything an agent or a person copied out of ai-memory",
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
    /// One exact value to remove as well, for a credential no rule matches.
    /// Root only. Never logged or echoed.
    #[serde(default)]
    value: Option<String>,
    /// Mandatory for a run that writes: redaction cannot be undone.
    #[serde(default)]
    confirm: bool,
    /// Report without writing. Always wins over `confirm`.
    #[serde(default)]
    dry_run: bool,
    /// After an apply, rebuild the FTS indexes and `VACUUM` if this run or an
    /// earlier one rewrote something, so the old bytes leave the database
    /// file.
    #[serde(default)]
    compact: bool,
}

/// One store's totals.
#[derive(Debug, Serialize)]
pub(crate) struct RedactTableReport {
    table: &'static str,
    rows_scanned: u64,
    rows_redacted: u64,
    /// Rows that changed between the scan and the write and were left for
    /// the next run.
    rows_skipped: u64,
    redactions: u64,
}

/// One redaction kind and how many were (or would be) added.
#[derive(Debug, Serialize)]
pub(crate) struct RedactKind {
    kind: String,
    count: u64,
}

/// Where matches were found. Ids and paths only, never text, and a path or
/// name that itself carries a credential is masked
/// ([`Sanitizer::mask_name`]), as everywhere in the report.
#[derive(Debug, Serialize)]
pub(crate) struct RedactLocation {
    table: &'static str,
    workspace: String,
    project: String,
    record: String,
    rows: u64,
    redactions: u64,
}

/// A wiki file without an index row: a hook event ledger or a pending
/// proposal sidecar.
#[derive(Debug, Serialize)]
pub(crate) struct RedactFile {
    kind: &'static str,
    workspace: String,
    project: String,
    path: String,
    lines: u64,
    redactions: u64,
    rewritten: bool,
    #[serde(skip)]
    kinds: BTreeMap<String, u64>,
}

/// A project whose ledgers or sidecars could not be listed or read, so the
/// run cannot say whether they hold a match. Names only, never the error
/// text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct RedactUnreadable {
    /// `event_ledger` or `auto_improve_sidecar`.
    kind: &'static str,
    workspace: String,
    project: String,
}

/// Projects whose wiki files a pass could not read, collected across every
/// pass of a run.
type Unreadable = std::collections::BTreeSet<RedactUnreadable>;

/// A live page the run could not rewrite.
#[derive(Debug, Serialize)]
pub(crate) struct RedactPageFailure {
    workspace: String,
    project: String,
    path: String,
    reason: &'static str,
}

/// A copy this command scans but never rewrites.
#[derive(Debug, Serialize)]
pub(crate) struct RedactUncovered {
    /// `git_history` or `raw_segments`.
    store: &'static str,
    /// Wiki-relative or data-directory-relative path.
    path: String,
}

/// What an apply left behind, from the scan after it.
#[derive(Debug, Default, Serialize)]
pub(crate) struct RedactRemaining {
    rows: u64,
    pages: u64,
    files: u64,
}

/// Wire-format report of `POST /admin/redact`.
#[derive(Debug, Serialize)]
pub(crate) struct RedactReport {
    mode: &'static str,
    dry_run: bool,
    /// Whether an exact value was searched for as well.
    literal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    tables: Vec<RedactTableReport>,
    files: Vec<RedactFile>,
    files_truncated: bool,
    /// Projects whose ledgers or sidecars could not be read
    /// (`files_unreadable`).
    files_unreadable: Vec<RedactUnreadable>,
    pages_rewritten: u64,
    page_failures: Vec<RedactPageFailure>,
    page_failures_truncated: bool,
    kinds: Vec<RedactKind>,
    locations: Vec<RedactLocation>,
    locations_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint: Option<String>,
    /// After an apply: what the scan after it still found.
    #[serde(skip_serializing_if = "Option::is_none")]
    remaining: Option<RedactRemaining>,
    /// Paths, names and keys that carry a credential, counted by column.
    /// This command never rewrites them (`names_match`).
    names: Vec<RedactNameMatch>,
    uncovered: Vec<RedactUncovered>,
    uncovered_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    compaction: Option<CompactReport>,
    /// Why the value may still be stored, as stable codes:
    /// `matches_found` (a preview found some), `matches_remain` (an apply
    /// left some), `files_unreadable` (a project's ledgers or sidecars could
    /// not be read), `names_match` (a path, a name or a key carries one),
    /// `git_history`, `git_history_unscanned`, `raw_segments`,
    /// `free_pages` (the old bytes of rows this run or an earlier one
    /// rewrote, or of a name it reported, stay in the database file until a
    /// compaction), `wal_busy` (a
    /// reader kept this run's compaction from finishing, so they are still
    /// there). Empty means nothing this server can see still holds it.
    incomplete: Vec<&'static str>,
    complete: bool,
    not_covered: &'static [&'static str],
}

type HandlerError = (StatusCode, Json<serde_json::Value>);

fn bad_request(message: &str) -> HandlerError {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message })),
    )
}

fn forbidden(e: ai_memory_core::AuthzError) -> HandlerError {
    (
        authz_status(e),
        Json(serde_json::json!({ "error": e.message() })),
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
        // An apply scrubs on a reader and sends only the changed rows to the
        // writer, compare-and-set, so the single writer never holds a
        // transaction open while 32 MiB of text is scrubbed.
        let out = if apply {
            ai_memory_store::redact_stored_apply_batch(
                &state.reader,
                &state.writer,
                batch,
                sanitizer.clone(),
            )
            .await?
        } else {
            state
                .reader
                .redact_stored_preview(batch, sanitizer.clone())
                .await?
        };
        total.rows_scanned += out.rows_scanned;
        total.rows_redacted += out.rows_redacted;
        total.rows_skipped += out.rows_skipped;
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

/// Every project, with its workspace and names, for the report and for the
/// per-project file walks. The names are masked: nothing here looks a project
/// up by name.
async fn projects(
    state: &AdminState,
    sanitizer: &Sanitizer,
) -> StoreResult<Vec<(WorkspaceId, ProjectId, String, String)>> {
    let sanitizer = sanitizer.clone();
    state
        .reader
        .with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT w.id, p.id, w.name, p.name FROM projects p \
                 JOIN workspaces w ON w.id = p.workspace_id ORDER BY w.name, p.name",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (ws, proj, ws_name, proj_name) = row?;
                out.push((
                    WorkspaceId::from_slice(&ws)?,
                    ProjectId::from_slice(&proj)?,
                    sanitizer.mask_name(&ws_name),
                    sanitizer.mask_name(&proj_name),
                ));
            }
            Ok(out)
        })
        .await
}

/// Managed-run transcript segments under `<data_dir>/raw/` for the scope, as
/// relative paths: those the events record, and every file beside them. A
/// repeated upload leaves a segment that no event records.
async fn segment_paths(
    state: &AdminState,
    scope: Option<(WorkspaceId, ProjectId)>,
) -> StoreResult<BTreeSet<String>> {
    let (ws, proj) = match scope {
        Some((ws, proj)) => (Some(ws.as_bytes().to_vec()), Some(proj.as_bytes().to_vec())),
        None => (None, None),
    };
    let (mut paths, workstreams) = state
        .reader
        .with_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT e.segment_path FROM workstream_events e \
                 JOIN workstreams w ON w.id = e.workstream_id \
                 WHERE e.segment_path IS NOT NULL \
                   AND (?1 IS NULL OR (w.workspace_id = ?1 AND w.project_id = ?2))",
            )?;
            let paths = stmt
                .query_map(rusqlite::params![ws, proj], |row| row.get(0))?
                .collect::<Result<BTreeSet<String>, _>>()?;
            let mut stmt = conn.prepare(
                "SELECT id FROM workstreams \
                 WHERE ?1 IS NULL OR (workspace_id = ?1 AND project_id = ?2)",
            )?;
            let mut workstreams = Vec::new();
            let mut rows = stmt.query(rusqlite::params![ws, proj])?;
            while let Some(row) = rows.next()? {
                workstreams.push(WorkstreamId::from_slice(&row.get::<_, Vec<u8>>(0)?)?);
            }
            Ok((paths, workstreams))
        })
        .await?;
    for workstream in workstreams {
        let dir = format!("workstreams/{workstream}/segments");
        match std::fs::read_dir(state.data_dir.join("raw").join(&dir)) {
            // An entry that cannot be listed stands for the directory, which
            // fails to open as a segment, like the case below.
            Ok(entries) => paths.extend(entries.map(|entry| match entry {
                Ok(entry) => format!("{dir}/{}", entry.file_name().to_string_lossy()),
                Err(_) => dir.clone(),
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Opening the directory as a segment fails too, which lists it
            // rather than call the run complete.
            Err(_) => {
                paths.insert(dir);
            }
        }
    }
    Ok(paths)
}

/// Whether a raw segment holds text `sanitizer` would redact. A recorded
/// path that is not a plain relative path under `raw/` is never opened.
fn segment_matches(data_dir: &Path, relative: &str, sanitizer: &Sanitizer) -> bool {
    use std::io::BufRead as _;
    let rel = Path::new(relative);
    if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return false;
    }
    let file = match std::fs::File::open(data_dir.join("raw").join(rel)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        // A segment that exists but cannot be read may still hold the value:
        // list it rather than call the run complete.
        Err(_) => return true,
    };
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return false,
            // Lossy, so an invalid byte cannot end the scan early or hide a
            // credential beside it.
            Ok(_) => {
                if ai_memory_store::rescrub_text(sanitizer, &String::from_utf8_lossy(&line))
                    .is_some()
                {
                    return true;
                }
            }
            Err(_) => return true,
        }
    }
}

/// Log a page the run could not read or rewrite. Its path, which the error
/// text can repeat, may hold the credential this run removes.
fn log_page_failure(wiki: &Wiki, path: &PagePath, error: &ai_memory_wiki::WikiError, what: &str) {
    let sanitizer = wiki.sanitizer();
    warn!(
        error = %sanitizer.mask_name(&error.to_string()),
        path = %sanitizer.mask_name(path.as_str()),
        "{what}"
    );
}

/// Rewrite one live page from its file through the wiki, conditional on the
/// version the scan saw still being the latest.
async fn rewrite_live_page(
    wiki: &Wiki,
    hit: &RedactHit,
    actor: &ai_memory_core::ActorContext,
    admission_ctx: Option<AdmissionContext>,
) -> Result<(), &'static str> {
    let (Some(page_id), Some(ws), Some(proj)) = (hit.page_id, hit.workspace_id, hit.project_id)
    else {
        return Err("no_version");
    };
    let path = PagePath::new(hit.record.clone()).map_err(|_| "invalid_path")?;
    let md = match wiki.read_page_async(ws, proj, &path).await {
        Ok(md) => md,
        Err(e) if is_missing_wiki_file(&e) => return Err("file_missing"),
        Err(e) => {
            log_page_failure(wiki, &path, &e, "redact: page file unreadable");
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
    // A page with no title of its own is titled after its file name, which is
    // not rewritten: store the redacted title, or the next scan finds it again.
    let derived = ai_memory_wiki::derive_title(&md.frontmatter, &md.body, &path);
    let title = (derived == ai_memory_wiki::derive_title(&serde_json::Value::Null, "", &path))
        .then(|| wiki.sanitizer().scrub(&derived))
        .filter(|scrubbed| *scrubbed != derived);
    let request = WritePageRequest {
        workspace_id: ws,
        project_id: proj,
        path: path.clone(),
        frontmatter: md.frontmatter,
        body: md.body,
        tier,
        pinned,
        title,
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
            log_page_failure(wiki, &path, &e, "redact: page rewrite failed");
            Err("write_failed")
        }
    }
}

/// Where matches were found, merged by record and capped at
/// [`MAX_LOCATIONS`] as they arrive: a record past the cap is counted in the
/// totals but never stored.
type LocationKey = (RedactTable, String, String);

/// Accumulates one pass over the stores.
#[derive(Default)]
struct Pass {
    tables: Vec<RedactTableReport>,
    kinds: BTreeMap<String, u64>,
    locations: BTreeMap<LocationKey, RedactHit>,
    locations_truncated: bool,
    /// Live pages to rewrite: the work list, so it is not capped. One small
    /// entry per matching live page.
    live: Vec<RedactHit>,
    rows: u64,
}

impl Pass {
    fn add(&mut self, table: RedactTable, out: RedactBatchOutcome) {
        let redactions = out.kinds.values().sum();
        for (kind, n) in out.kinds {
            *self.kinds.entry(kind).or_insert(0) += n;
        }
        if table == RedactTable::LivePages {
            self.live.extend(out.hits.iter().cloned());
        } else {
            self.rows += out.rows_redacted;
        }
        self.tables.push(RedactTableReport {
            table: table.as_str(),
            rows_scanned: out.rows_scanned,
            rows_redacted: out.rows_redacted,
            rows_skipped: out.rows_skipped,
            redactions,
        });
        // A record that spans batches arrives once per batch; report it once.
        for hit in out.hits {
            let project = hit.project_id.map(|p| p.to_string()).unwrap_or_default();
            let key = (hit.table, project, hit.record.clone());
            if let Some(seen) = self.locations.get_mut(&key) {
                seen.rows += hit.rows;
                seen.redactions += hit.redactions;
            } else if self.locations.len() < MAX_LOCATIONS {
                self.locations.insert(key, hit);
            } else {
                self.locations_truncated = true;
            }
        }
    }
}

/// Everything one run needs besides the request.
struct Run<'a> {
    state: &'a AdminState,
    wiki: &'a Wiki,
    sanitizer: &'a Sanitizer,
    scope: Option<(WorkspaceId, ProjectId)>,
    projects: Vec<(WorkspaceId, ProjectId, String, String)>,
}

impl Run<'_> {
    fn names(&self, proj: Option<ProjectId>) -> (String, String) {
        proj.and_then(|proj| {
            self.projects
                .iter()
                .find(|(_, p, _, _)| *p == proj)
                .map(|(_, _, ws, p)| (ws.clone(), p.clone()))
        })
        .unwrap_or_else(|| {
            (
                "-".to_string(),
                proj.map_or_else(|| "-".to_string(), |p| p.to_string()),
            )
        })
    }

    fn in_scope(&self) -> Vec<(WorkspaceId, ProjectId, String, String)> {
        self.projects
            .iter()
            .filter(|(ws, proj, _, _)| self.scope.is_none_or(|s| s == (*ws, *proj)))
            .cloned()
            .collect()
    }

    async fn tables(
        &self,
        tables: &[RedactTable],
        apply: bool,
        pass: &mut Pass,
    ) -> StoreResult<()> {
        for table in tables {
            let out = walk(self.state, *table, self.scope, self.sanitizer, apply).await?;
            pass.add(*table, out);
        }
        Ok(())
    }

    /// Ledgers, or pending proposal sidecars, of every project in scope. A
    /// project whose files cannot be read goes into `unreadable`: the run
    /// cannot tell whether they hold a match, so it must not count as clean.
    async fn files(
        &self,
        sidecars: bool,
        apply: bool,
        unreadable: &mut Unreadable,
    ) -> Vec<RedactFile> {
        let mut out = Vec::new();
        let kind = if sidecars {
            "auto_improve_sidecar"
        } else {
            "event_ledger"
        };
        for (ws, proj, ws_name, proj_name) in self.in_scope() {
            let found = if sidecars {
                self.wiki
                    .rescrub_auto_improve_sidecars(ws, proj, apply)
                    .await
            } else {
                self.wiki.rescrub_event_ledgers(ws, proj, apply).await
            };
            let found: Vec<(ai_memory_wiki::FileRescrub, bool)> = match found {
                Ok(found) => found,
                Err(e) => {
                    warn!(
                        error = %self.sanitizer.mask_name(&e.to_string()),
                        workspace = %ws_name,
                        project = %proj_name,
                        kind,
                        "redact: could not read a project's wiki files"
                    );
                    unreadable.insert(RedactUnreadable {
                        kind,
                        workspace: ws_name,
                        project: proj_name,
                    });
                    continue;
                }
            };
            for (file, rewritten) in found {
                out.push(RedactFile {
                    kind,
                    workspace: ws_name.clone(),
                    project: proj_name.clone(),
                    path: self.sanitizer.mask_name(&file.path),
                    lines: file.lines,
                    redactions: file.kinds.values().sum(),
                    rewritten,
                    kinds: file.kinds,
                });
            }
        }
        out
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
    let level = level_ext
        .as_ref()
        .map(|axum::Extension(level)| *level)
        .unwrap_or(ai_memory_core::AuthLevel::Anonymous);
    if !req.allow_text.is_empty() {
        level
            .authorize(ai_memory_core::Capability::RedactionExemption, true)
            .map_err(forbidden)?;
    }
    if req.value.is_some() {
        level
            .authorize(ai_memory_core::Capability::LiteralRedaction, true)
            .map_err(forbidden)?;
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

    // Raw `allow_text` entries and the value are never logged or echoed.
    let mut sanitizer = state.wiki.sanitizer().clone();
    if !req.allow_text.is_empty() {
        let allow_text = ai_memory_core::validate_allow_text(&req.allow_text).map_err(|err| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": err.message() })),
            )
        })?;
        sanitizer = sanitizer.with_extra_allowlist(&allow_text);
    }
    if let Some(value) = req.value.as_deref() {
        sanitizer = sanitizer.with_literal(value).map_err(|err| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": err.message() })),
            )
        })?;
    }
    let actor = actor_ext
        .map(|axum::Extension(actor)| actor)
        .unwrap_or_else(ai_memory_core::ActorContext::anonymous);
    let job = Job {
        wiki: if !req.allow_text.is_empty() || req.value.is_some() {
            state.wiki.clone().with_sanitizer(sanitizer.clone())
        } else {
            state.wiki.clone()
        },
        state,
        sanitizer,
        scope,
        apply,
        compact: req.compact,
        literal: req.value.is_some(),
        allow_text: req.allow_text.len(),
        workspace,
        project,
        skip_webhooks: skip_webhooks_for_admin_request(level_ext, &headers),
        actor,
    };
    // The run finishes on its own task: a client that disconnects or a proxy
    // that times out drops this future, never a page write half done, and
    // the audit row is still written.
    tokio::spawn(execute(job))
        .await
        .map_err(|e| internal_err(e.to_string()))?
        .map(Json)
}

/// Everything a run needs, owned, so it can run on its own task.
struct Job {
    state: Arc<AdminState>,
    wiki: Wiki,
    sanitizer: Sanitizer,
    scope: Option<(WorkspaceId, ProjectId)>,
    apply: bool,
    compact: bool,
    literal: bool,
    /// How many `allow_text` entries were passed; the entries themselves
    /// never leave the request.
    allow_text: usize,
    workspace: Option<String>,
    project: Option<String>,
    skip_webhooks: Vec<String>,
    actor: ai_memory_core::ActorContext,
}

async fn execute(job: Job) -> Result<RedactReport, HandlerError> {
    let Job {
        state,
        wiki,
        sanitizer,
        scope,
        apply,
        compact: want_compact,
        literal,
        allow_text,
        workspace,
        project,
        skip_webhooks,
        actor,
    } = job;
    let wiki = &wiki;
    let store_err = |e: ai_memory_store::StoreError| internal_err(e.to_string());
    let run = Run {
        state: &state,
        wiki,
        sanitizer: &sanitizer,
        scope,
        projects: projects(&state, &sanitizer).await.map_err(store_err)?,
    };

    let mut pass = Pass::default();
    // Raw history first, so a consolidation running meanwhile cannot
    // rebuild a page from text that still holds the value. Proposal rows go
    // before their sidecars, which are rendered from them.
    run.tables(&RedactTable::RAW_HISTORY, apply, &mut pass)
        .await
        .map_err(store_err)?;
    let mut unreadable = Unreadable::new();
    let mut files = run.files(true, apply, &mut unreadable).await;

    // Live pages: scanned on the reader, rewritten through the wiki.
    run.tables(&[RedactTable::LivePages], false, &mut pass)
        .await
        .map_err(store_err)?;
    let mut pages_rewritten = 0;
    let mut page_failures = Vec::new();
    let mut page_failures_truncated = false;
    let mut checkpoint = None;
    if apply {
        for hit in &pass.live {
            let admission_ctx = Some(AdmissionContext {
                op: AdmissionOp::WritePage,
                skip_webhooks: skip_webhooks.clone(),
                ..AdmissionContext::default()
            });
            match rewrite_live_page(wiki, hit, &actor, admission_ctx).await {
                Ok(()) => pages_rewritten += 1,
                Err(_) if page_failures.len() >= MAX_LOCATIONS => page_failures_truncated = true,
                Err(reason) => {
                    let (ws, proj) = run.names(hit.project_id);
                    page_failures.push(RedactPageFailure {
                        workspace: ws,
                        project: proj,
                        path: sanitizer.mask_name(&hit.record),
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

    // Then the versions the live rewrites just superseded, which are history
    // now, and what is derived from page text.
    run.tables(&[RedactTable::PageHistory], apply, &mut pass)
        .await
        .map_err(store_err)?;
    run.tables(&RedactTable::AFTER_PAGES, apply, &mut pass)
        .await
        .map_err(store_err)?;
    files.extend(run.files(false, apply, &mut unreadable).await);

    let mut incomplete = Vec::new();
    let found = pass.rows > 0 || !pass.live.is_empty() || !files.is_empty();
    let remaining = if apply {
        let mut verify = Pass::default();
        let mut all = RedactTable::RAW_HISTORY.to_vec();
        all.extend([RedactTable::LivePages, RedactTable::PageHistory]);
        all.extend(RedactTable::AFTER_PAGES);
        run.tables(&all, false, &mut verify)
            .await
            .map_err(store_err)?;
        let left = run.files(true, false, &mut unreadable).await.len()
            + run.files(false, false, &mut unreadable).await.len();
        let remaining = RedactRemaining {
            rows: verify.rows,
            pages: verify.live.len() as u64,
            files: left as u64,
        };
        if remaining.rows + remaining.pages + remaining.files > 0 {
            incomplete.push("matches_remain");
        }
        Some(remaining)
    } else {
        if found {
            incomplete.push("matches_found");
        }
        None
    };

    if !unreadable.is_empty() {
        incomplete.push("files_unreadable");
    }

    // After the writes, so a row this run deleted is not counted.
    let names = state
        .reader
        .redact_names(scope, sanitizer.clone())
        .await
        .map_err(store_err)?;
    if !names.is_empty() {
        incomplete.push("names_match");
    }

    let mut uncovered = Vec::new();
    match wiki
        .scan_history_for_redaction(scope, HISTORY_SCAN_COMMITS)
        .await
    {
        Ok(history) => {
            if !history.paths.is_empty() {
                incomplete.push("git_history");
            }
            if history.truncated {
                incomplete.push("git_history_unscanned");
            }
            uncovered.extend(history.paths.into_iter().map(|path| RedactUncovered {
                store: "git_history",
                path: sanitizer.mask_name(&path),
            }));
        }
        Err(e) => {
            warn!(
                error = %sanitizer.mask_name(&e.to_string()),
                "redact: the wiki git history could not be scanned"
            );
            incomplete.push("git_history_unscanned");
        }
    }
    let segments = segment_paths(&state, scope).await.map_err(store_err)?;
    let data_dir = state.data_dir.clone();
    let scan_sanitizer = sanitizer.clone();
    let matched_segments = tokio::task::spawn_blocking(move || {
        segments
            .into_iter()
            .filter(|path| segment_matches(&data_dir, path, &scan_sanitizer))
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| internal_err(e.to_string()))?;
    if !matched_segments.is_empty() {
        incomplete.push("raw_segments");
    }
    uncovered.extend(matched_segments.into_iter().map(|path| RedactUncovered {
        store: "raw_segments",
        path: sanitizer.mask_name(&format!("raw/{path}")),
    }));
    let uncovered_truncated = uncovered.len() > MAX_LOCATIONS;
    uncovered.truncate(MAX_LOCATIONS);

    // An asked-for compaction always runs: a row deleted before this run left
    // its bytes in the file, and nothing records that. Without one, the store
    // knows what is owed: the bytes an earlier run left behind are still there
    // when this one finds nothing to rewrite.
    let mut compaction = None;
    let reclaim_owed = if apply && want_compact {
        compaction = compact(&state).await;
        compaction.as_ref().is_none_or(|done| !done.wal_truncated)
    } else {
        state
            .reader
            .redact_reclaim_pending()
            .await
            .map_err(store_err)?
    };
    if reclaim_owed {
        incomplete.push(if compaction.is_some() {
            "wal_busy"
        } else {
            "free_pages"
        });
    }

    let locations = std::mem::take(&mut pass.locations)
        .into_values()
        .map(|hit| {
            let (ws, proj) = run.names(hit.project_id);
            RedactLocation {
                table: hit.table.as_str(),
                workspace: ws,
                project: proj,
                record: sanitizer.mask_name(&hit.record),
                rows: hit.rows,
                redactions: hit.redactions,
            }
        })
        .collect();
    let mut kinds = pass.kinds;
    for (kind, n) in files.iter().flat_map(|file| file.kinds.iter()) {
        *kinds.entry(kind.clone()).or_insert(0) += n;
    }
    let files_rewritten = files.iter().filter(|f| f.rewritten).count();
    let files_truncated = files.len() > MAX_LOCATIONS;
    files.truncate(MAX_LOCATIONS);
    // One entry per project and kind, so bounded by the project count.
    let files_unreadable: Vec<RedactUnreadable> = unreadable.into_iter().collect();

    if apply {
        // One row per applied run, written last so the run never scans it.
        // Counts and flags only: never the value or the `allow_text` entries.
        let detail = serde_json::json!({
            "actor_user": actor.user,
            "actor_agent": actor.agent,
            "scope": if scope.is_some() { "project" } else { "all" },
            "literal": literal,
            "allow_text_entries": allow_text,
            "rows_redacted": pass.rows,
            "pages_rewritten": pages_rewritten,
            "files_rewritten": files_rewritten,
            "compacted": compaction.is_some(),
            "incomplete": &incomplete,
        })
        .to_string();
        if let Err(e) = state
            .writer
            .record_redact_run(scope, detail, !names.is_empty())
            .await
        {
            warn!(error = %e, "redact: the audit row could not be written");
        }
    }

    Ok(RedactReport {
        mode: "rescrub",
        dry_run: !apply,
        literal,
        workspace: workspace.map(|name| sanitizer.mask_name(&name)),
        project: project.map(|name| sanitizer.mask_name(&name)),
        tables: pass.tables,
        files,
        files_truncated,
        files_unreadable,
        pages_rewritten,
        page_failures,
        page_failures_truncated,
        kinds: kinds
            .into_iter()
            .map(|(kind, count)| RedactKind { kind, count })
            .collect(),
        locations,
        locations_truncated: pass.locations_truncated,
        checkpoint,
        remaining,
        complete: incomplete.is_empty(),
        incomplete,
        names,
        uncovered,
        uncovered_truncated,
        compaction,
        not_covered: NOT_COVERED,
    })
}

/// Run one compaction in the shared single-flight slot and wait for it.
/// `None` when another compaction holds the slot or this one failed: the
/// report then says the old bytes are still in the file.
async fn compact(state: &AdminState) -> Option<CompactReport> {
    let (database_bytes, reclaimable_bytes) = match state.reader.storage_status().await {
        Ok(storage) => (
            Some(storage.database_bytes),
            Some(storage.reclaimable_bytes),
        ),
        Err(_) => (None, None),
    };
    let (job_id, _) = state
        .compact_jobs
        .try_start(database_bytes, reclaimable_bytes)
        .ok()?;
    match spawn_compaction(state, job_id).await {
        Ok(Ok(report)) => Some(report),
        Ok(Err(error)) => {
            warn!(%error, "redact: compaction failed");
            None
        }
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(record: usize) -> RedactHit {
        RedactHit {
            table: RedactTable::Observations,
            workspace_id: None,
            project_id: None,
            record: format!("r{record}"),
            page_id: None,
            rows: 1,
            redactions: 2,
        }
    }

    /// Locations are merged and capped as they arrive, so a store with
    /// millions of matching records never holds them all in memory; the
    /// totals still count every one.
    #[test]
    fn locations_are_capped_as_they_arrive_and_totals_stay_exact() {
        let mut pass = Pass::default();
        for chunk in 0..3 {
            let hits: Vec<RedactHit> = (chunk * 400..(chunk + 1) * 400).map(hit).collect();
            pass.add(
                RedactTable::Observations,
                RedactBatchOutcome {
                    rows_scanned: 400,
                    rows_redacted: 400,
                    kinds: BTreeMap::from([("custom".to_string(), 800)]),
                    hits,
                    ..RedactBatchOutcome::default()
                },
            );
        }
        assert_eq!(pass.locations.len(), MAX_LOCATIONS);
        assert!(pass.locations_truncated);
        assert_eq!(pass.rows, 1200);
        assert_eq!(pass.kinds["custom"], 2400);
        // A record already kept still merges past the cap.
        pass.add(
            RedactTable::Observations,
            RedactBatchOutcome {
                hits: vec![hit(0)],
                ..RedactBatchOutcome::default()
            },
        );
        let first = pass.locations.values().find(|h| h.record == "r0").unwrap();
        assert_eq!(first.rows, 2);
    }
}
