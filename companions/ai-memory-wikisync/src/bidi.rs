//! Two-way sync (#986, slices 3 and 4): repository edits flow back to the
//! server through the public `memory_write_page` and `memory_delete_page`
//! tools, server edits flow out as in `export`.
//!
//! Every page in an allowlisted family is classified from three versions:
//! the repository file, the state entry (what the last sync wrote), and the
//! server page rendered into file bytes. A change on one side is applied to
//! the other; a change on both sides is a conflict that only `--prefer`
//! resolves. Deletes are reported unless `--propagate-deletes` asks for them,
//! and even then only a side unchanged since the last sync is deleted.
//!
//! Nothing is written unless `--apply` is passed and nothing in the plan is
//! refused. Every server write and delete carries the version the plan was
//! classified against (`expected_page_id`, or `create_only` for a new page),
//! so a page that changes between classification and write is refused by the
//! server, reported, and left for the next run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::client::{ApiClient, ApiPage};
use crate::mcp::{self, McpClient, Precondition, PreconditionFailed, Scope};
use crate::page_file::{self, PageMeta};
use crate::state::{self, PageState, SyncState};
use crate::sync::{self, Mode, RunArgs, write_if_unchanged};
use crate::{MAX_BODY_BYTES, MAX_PAGES, paths};

/// Server frontmatter keys a `memory_write_page` import writes back, or
/// the server regenerates on every write. A page carrying any other key
/// (a consolidated page's `summary`, `sources`, `kind`, …) would lose it,
/// because the tool clears what the call omits.
const RECREATED_KEYS: &[&str] = &[
    "title",
    "tier",
    "pinned",
    "tags",
    "type",
    "generated",
    "last_modified_by",
];

/// The OKF type the server's `okf::derive_type` would assign to a full
/// `memory_write_page` here. Imports cannot carry a semantic `kind` or
/// `slot_kind` override; the existing metadata check refuses those keys.
fn imported_okf_type(path: &str) -> &'static str {
    match paths::family_of(path) {
        "sessions" => "Session Summary",
        "_rules" => "Rule",
        "gotchas" => "Gotcha",
        "decisions" => "Decision",
        "procedures" => "Procedure",
        "concepts" => "Concept",
        "runbooks" => "Runbook",
        "_slots" => "State",
        "_lint" => "Lint Report",
        "_pending" => "Pending Note",
        _ => "Note",
    }
}

/// Which side wins a page changed on both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefer {
    Repo,
    Server,
}

/// How `decide` treats conflicts and deletes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Policy {
    /// Which side wins a page changed on both sides.
    pub prefer: Option<Prefer>,
    /// Propagate a delete instead of only reporting it.
    pub propagate_deletes: bool,
}

/// What the server holds for one path.
#[derive(Debug, Clone, Copy)]
pub enum ServerSide<'a> {
    /// Not in the listing: never created, or deleted.
    Absent,
    /// `304`: unchanged since the ETag recorded with the base.
    NotModified,
    /// The page rendered into file bytes, with its latest version id if known.
    Rendered(&'a [u8], Option<&'a str>),
}

/// The decision for one page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Unchanged,
    /// Server to repository.
    Export {
        create: bool,
    },
    /// Repository to server.
    Import {
        create: bool,
    },
    /// Changed on both sides (or deleted on one, changed on the other), and
    /// no `--prefer`.
    Conflict,
    /// Delete the server page: the repository deleted the file.
    DeleteOnServer,
    /// Delete the repository file: the server deleted the page.
    DeleteInRepo,
    /// The server no longer has a page the last sync saw; reported only.
    DeletedOnServer,
    /// The repository no longer has a file the last sync wrote; reported only.
    DeletedInRepo,
    /// Gone from both sides: only the state entry remains, and it is dropped.
    GoneOnBothSides,
}

/// Decide one page from its three versions. Pure, so the matrix is testable
/// without a server.
pub fn decide(
    disk: Option<&[u8]>,
    base: Option<&PageState>,
    server: ServerSide<'_>,
    policy: Policy,
) -> Action {
    decide_with_legacy_export(disk, base, server, policy, false, None)
}

fn decide_with_legacy_export(
    disk: Option<&[u8]>,
    base: Option<&PageState>,
    server: ServerSide<'_>,
    policy: Policy,
    base_is_old_export: bool,
    frontmatter_hash: Option<&str>,
) -> Action {
    let disk_hash = disk.map(state::sha256_hex);
    let disk_is_base = matches!((&disk_hash, base), (Some(disk), Some(base)) if *disk == base.hash);
    let prefer = policy.prefer;
    match server {
        ServerSide::Absent => match (disk.is_some(), base.is_some()) {
            (true, false) => Action::Import { create: true },
            (true, true) if !policy.propagate_deletes => Action::DeletedOnServer,
            (true, true) if disk_is_base => Action::DeleteInRepo,
            (true, true) => match prefer {
                Some(Prefer::Repo) => Action::Import { create: true },
                Some(Prefer::Server) => Action::DeleteInRepo,
                None => Action::Conflict,
            },
            (false, true) => Action::GoneOnBothSides,
            (false, false) => Action::Unchanged,
        },
        // A 304 proves the server unchanged since the base.
        ServerSide::NotModified => match (disk.is_some(), base.is_some()) {
            (false, true) if policy.propagate_deletes => Action::DeleteOnServer,
            (false, true) => Action::DeletedInRepo,
            (false, false) => Action::Unchanged,
            (true, _) if disk_is_base => Action::Unchanged,
            (true, _) => Action::Import { create: false },
        },
        ServerSide::Rendered(server, page_id) => {
            let server_hash = state::sha256_hex(server);
            let same_version = base
                .and_then(|base| base.page_id.as_deref())
                .zip(page_id)
                .map(|(old, current)| old == current);
            let metadata_changed = base
                .and_then(|base| base.frontmatter_hash.as_deref())
                .zip(frontmatter_hash)
                .is_some_and(|(previous, current)| previous != current);
            let server_is_base = base.is_some_and(|base| {
                if base.pending_readback {
                    // The index may still return the acknowledged ID after a
                    // wiki edit. Older state only has the submitted file hash.
                    same_version == Some(true)
                        && base.pending_export_hash.as_ref().unwrap_or(&base.hash) == &server_hash
                } else {
                    // The id comes from the index, which can lag a wiki edit.
                    // Allow a rendering change only for a known old export.
                    base.hash == server_hash || (base_is_old_export && same_version == Some(true))
                }
            });
            match disk_hash {
                None if base.is_none() => Action::Export { create: true },
                None if !policy.propagate_deletes => Action::DeletedInRepo,
                // An edit to an unexported field can leave both the bytes
                // and the indexed ID unchanged until reindexing.
                None if server_is_base && same_version != Some(false) && !metadata_changed => {
                    Action::DeleteOnServer
                }
                None => match prefer {
                    Some(Prefer::Repo) => Action::DeleteOnServer,
                    Some(Prefer::Server) => Action::Export { create: true },
                    None => Action::Conflict,
                },
                Some(disk) if disk == server_hash => Action::Unchanged,
                Some(_) if disk_is_base => Action::Export { create: false },
                Some(_) if server_is_base => Action::Import { create: false },
                Some(_) => match prefer {
                    Some(Prefer::Repo) => Action::Import { create: false },
                    Some(Prefer::Server) => Action::Export { create: false },
                    None => Action::Conflict,
                },
            }
        }
    }
}

/// Server frontmatter keys an import would clear, sorted.
pub fn keys_an_import_would_clear(frontmatter: &Value) -> Vec<String> {
    let Some(map) = frontmatter.as_object() else {
        return Vec::new();
    };
    let mut keys: Vec<String> = map
        .keys()
        .filter(|key| !RECREATED_KEYS.contains(&key.as_str()))
        .cloned()
        .collect();
    // The API's pinned flag is always boolean, even when a reindexed
    // file has a different value in its frontmatter. A full write would
    // drop that value just as it would drop a non-string title or tag.
    for key in ["pinned", "tags", "title", "type"] {
        let Some(value) = map.get(key).filter(|value| !value.is_null()) else {
            continue;
        };
        let exported = match key {
            "pinned" => value.is_boolean(),
            "tags" => value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)),
            _ => value.is_string(),
        };
        if !exported {
            keys.push(key.to_owned());
        }
    }
    keys.sort();
    keys
}

/// Arguments of `sync`.
#[derive(Debug, Clone)]
pub struct SyncArgs {
    pub run: RunArgs,
    pub prefer: Option<Prefer>,
    /// Propagate deletes instead of reporting them.
    pub propagate_deletes: bool,
    /// Ceiling on deletes in one run; more refuses the whole batch.
    pub max_deletes: usize,
}

/// Default `--max-deletes`.
pub const DEFAULT_MAX_DELETES: usize = 10;

/// What `sync` does with its plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// Print the plan, write nothing.
    DryRun,
    /// Print the plan and perform it.
    Apply,
    /// Print the plan, write nothing, and report whether anything is pending
    /// (`--check`). A clone without a state file compares the repository with
    /// the server directly.
    Check,
}

/// Whether the repository and the server agree, as `--check` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    InSync,
    /// Imports, exports, deletes or unpropagated deletes are pending.
    Drift,
    /// Conflicts or refusals: a person has to decide.
    Blocked,
}

/// The plan's verdict, returned by every mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// Pages that differ between the two sides.
    pub pending: usize,
    /// Anything refused (a conflict, an invalid file, the delete ceiling).
    pub blocked: bool,
}

impl Outcome {
    pub fn status(self) -> CheckStatus {
        if self.blocked {
            CheckStatus::Blocked
        } else if self.pending > 0 {
            CheckStatus::Drift
        } else {
            CheckStatus::InSync
        }
    }
}

struct Import {
    path: String,
    create: bool,
    meta: PageMeta,
    body: String,
    disk: Vec<u8>,
    /// Server version the plan was classified against, sent as the write's
    /// precondition; `None` for a create, which is sent as `create_only`.
    expected_page_id: Option<String>,
}

struct Export {
    frontmatter_hash: Option<String>,
    path: String,
    create: bool,
    bytes: String,
    etag: Option<String>,
    page_id: Option<String>,
    /// Hash of the file the plan classified (`None`: no file). The write
    /// happens only while the file still matches it.
    expected_disk: Option<String>,
}

/// A server page to delete because its file was deleted.
struct ServerDelete {
    path: String,
    /// `None` only from a server that predates version ids.
    expected_page_id: Option<String>,
}

/// A repository file to delete because its page was deleted.
struct FileDelete {
    path: String,
    /// The file must still hash to this right before the delete.
    expected_hash: String,
}

/// A page the plan refuses to touch; any of these blocks `--apply`.
struct Refusal {
    path: String,
    reason: String,
}

#[derive(Default)]
struct Plan {
    imports: Vec<Import>,
    exports: Vec<Export>,
    server_deletes: Vec<ServerDelete>,
    file_deletes: Vec<FileDelete>,
    unchanged: Vec<String>,
    refused: Vec<Refusal>,
    /// A refusal of the whole batch (the delete ceiling).
    batch_refusal: Option<String>,
    notices: Vec<(String, &'static str)>,
    /// Pages that differ in a `--check` without state, where no base says
    /// which side changed.
    differs: Vec<String>,
    /// State to keep for pages this run leaves alone or adopts.
    adopted: BTreeMap<String, PageState>,
    forget: Vec<String>,
}

impl Plan {
    fn outcome(&self) -> Outcome {
        Outcome {
            pending: self.imports.len()
                + self.exports.len()
                + self.server_deletes.len()
                + self.file_deletes.len()
                + self.notices.len()
                + self.differs.len(),
            blocked: !self.refused.is_empty() || self.batch_refusal.is_some(),
        }
    }

    fn deletes(&self) -> usize {
        self.server_deletes.len() + self.file_deletes.len()
    }
}

/// What applying a plan did besides succeeding.
#[derive(Default)]
struct Applied {
    wrote_files: bool,
    deleted_files: Vec<String>,
    /// Pages left alone because they changed after classification.
    raced: Vec<String>,
}

/// Entry point behind `sync`.
pub async fn run(args: &SyncArgs, mode: SyncMode) -> Result<Outcome> {
    let run_args = &args.run;
    let families = sync::validate_allowlist(&run_args.include)?;
    let fs_mode = if mode == SyncMode::Apply {
        Mode::Apply
    } else {
        Mode::DryRun
    };
    let dest_root = sync::resolve_dest(&run_args.dest, fs_mode)?;
    let _write_lock = (mode == SyncMode::Apply)
        .then(|| state::acquire_write_lock(&dest_root))
        .transpose()?;
    let stateless_check = mode == SyncMode::Check && !state::state_path(&dest_root).exists();
    let scope = state::SyncScope::of(&run_args.server, &run_args.workspace, &run_args.project);
    let old_state = sync::baseline_for(state::load(&dest_root)?, &scope, run_args.adopt_scope)?;
    let api = ApiClient::new(&run_args.server, run_args.token.clone())?;

    let plan = build_plan(
        &api,
        args,
        &families,
        &dest_root,
        &old_state,
        stateless_check,
    )
    .await?;
    // A short reader must not mask the check verdict. An apply still
    // requires the plan to print successfully before we start writing.
    if let Err(error) = print_plan(run_args, &families, &plan, mode)
        && (mode == SyncMode::Apply || error.kind() != io::ErrorKind::BrokenPipe)
    {
        return Err(anyhow::Error::new(error).context("cannot write sync plan to stdout"));
    }
    let outcome = plan.outcome();

    if mode != SyncMode::Apply {
        return Ok(outcome);
    }
    if let Some(reason) = &plan.batch_refusal {
        bail!("{reason}");
    }
    if !plan.refused.is_empty() {
        bail!(
            "{} page(s) refused; nothing was written. Resolve them (or pass --prefer for \
             conflicts) and run again",
            plan.refused.len()
        );
    }
    let mcp = McpClient::new(&run_args.server, run_args.token.clone())?;
    if !plan.imports.is_empty() || !plan.server_deletes.is_empty() {
        ensure_conditional_writes(&mcp, &plan).await?;
    }
    let applied = apply_plan(&api, &mcp, run_args, &dest_root, &old_state, plan).await?;
    if applied.wrote_files {
        sync::print_git_hints(run_args)?;
    }
    if !applied.deleted_files.is_empty() {
        print_git_rm_hint(run_args, &applied.deleted_files)?;
    }
    if !applied.raced.is_empty() {
        bail!(
            "{} page(s) changed during this run and were left for the next sync: {}",
            applied.raced.len(),
            applied.raced.join(", ")
        );
    }
    Ok(outcome)
}

/// Check each precondition and tool needed by the planned server mutations.
async fn ensure_conditional_writes(mcp: &McpClient, plan: &Plan) -> Result<()> {
    let missing_id = plan
        .imports
        .iter()
        .any(|import| !import.create && import.expected_page_id.is_none())
        || plan
            .server_deletes
            .iter()
            .any(|delete| delete.expected_page_id.is_none());
    if missing_id {
        bail!("{}; nothing was written", mcp::server_too_old());
    }
    let mut required = Vec::new();
    if plan.imports.iter().any(|import| import.create) {
        required.push(("memory_write_page", "create_only"));
    }
    if plan.imports.iter().any(|import| !import.create) {
        required.push(("memory_write_page", "expected_page_id"));
    }
    if !plan.server_deletes.is_empty() {
        required.push(("memory_delete_page", "expected_page_id"));
    }
    if let Err(error) = mcp.ensure_conditional_tools(&required).await {
        bail!("{error:#}; nothing was written");
    }
    Ok(())
}

async fn build_plan(
    api: &ApiClient,
    args: &SyncArgs,
    families: &[String],
    dest_root: &Path,
    old_state: &SyncState,
    stateless_check: bool,
) -> Result<Plan> {
    let run_args = &args.run;
    let policy = Policy {
        prefer: args.prefer,
        propagate_deletes: args.propagate_deletes,
    };
    let mut plan = Plan::default();
    let listed = api
        .list_pages(&run_args.workspace, &run_args.project)
        .await?;
    let on_server: BTreeSet<String> = sync::select_pages(listed, families)?
        .into_iter()
        .map(|page| page.path)
        .collect();
    let in_repo = local_pages(dest_root, families, &mut plan.refused)?;
    // A symlink is refused once, by the walk, and never read or deleted.
    let refused_paths: BTreeSet<String> = plan
        .refused
        .iter()
        .map(|refusal| refusal.path.clone())
        .collect();
    let in_state = old_state
        .pages
        .keys()
        .filter(|path| {
            families
                .iter()
                .any(|family| paths::family_of(path) == family)
        })
        .cloned();
    let all: BTreeSet<String> = on_server
        .iter()
        .cloned()
        .chain(in_repo)
        .chain(in_state)
        .filter(|path| !refused_paths.contains(path))
        .collect();
    if all.len() > MAX_PAGES {
        bail!(
            "{} pages exceed the per-run ceiling of {MAX_PAGES}; narrow --include",
            all.len()
        );
    }
    paths::ensure_no_case_fold_collisions(&all.iter().cloned().collect::<Vec<_>>())?;

    for path in all {
        let disk = sync::read_disk(dest_root, &path)?;
        let base = old_state.pages.get(&path);
        let matching_base = base.filter(|base| {
            disk.as_ref()
                .is_some_and(|disk| state::sha256_hex(disk) == base.hash)
        });
        let mut current: Option<ApiPage> = None;
        let mut etag = None;
        let mut rendered = None;
        if on_server.contains(&path) {
            // An edited file needs metadata and a version id from the same
            // read we classify. Following a 304 with a full read could pick
            // up a concurrent edit and import over it without a conflict.
            let hint = matching_base.and_then(PageState::revalidation_etag);
            let read = api
                .read_page(&run_args.workspace, &run_args.project, &path, hint)
                .await?;
            etag = read.etag;
            if let Some(page) = read.page {
                rendered = Some(sync::render_page(&page)?);
                current = Some(page);
            }
        }
        // Export adds frontmatter after checking the body limit. Recognize
        // those exact bytes from the last sync or, on a fresh checkout,
        // from the server. Keep the file limit for new or edited input.
        if let Some(bytes) = disk.as_deref()
            && bytes.len() > MAX_BODY_BYTES
            && matching_base.is_none()
            && rendered.as_deref().map(str::as_bytes) != Some(bytes)
        {
            plan.refused.push(Refusal {
                path,
                reason: format!("file is larger than {MAX_BODY_BYTES} bytes"),
            });
            continue;
        }
        let server = match (&rendered, on_server.contains(&path)) {
            (Some(bytes), _) => ServerSide::Rendered(
                bytes.as_bytes(),
                current.as_ref().and_then(|page| page.id.as_deref()),
            ),
            (None, true) => ServerSide::NotModified,
            (None, false) => ServerSide::Absent,
        };
        let old_export = current
            .as_ref()
            .filter(|_| matching_base.is_none())
            .and_then(sync::derived_title_export);
        let base_is_old_export = base
            .zip(old_export.as_ref())
            .is_some_and(|(base, old)| state::sha256_hex(old.as_bytes()) == base.hash);
        let fresh_old_export = base.is_none()
            && old_export
                .as_ref()
                .is_some_and(|old| disk.as_deref() == Some(old.as_bytes()));
        let frontmatter_hash = current.as_ref().map(sync::hash_frontmatter);
        let action = if fresh_old_export {
            // Without a base an earlier build's export would be a conflict;
            // it holds nothing the server lacks, so rewrite it.
            Action::Export { create: false }
        } else {
            decide_with_legacy_export(
                disk.as_deref(),
                base,
                server,
                policy,
                base_is_old_export,
                frontmatter_hash.as_deref(),
            )
        };
        match action {
            Action::Unchanged => {
                if let Some(bytes) = &rendered {
                    plan.adopted.insert(
                        path.clone(),
                        PageState {
                            hash: state::sha256_hex(bytes.as_bytes()),
                            etag,
                            page_id: current.and_then(|page| page.id),
                            frontmatter_hash,
                            pending_readback: false,
                            pending_export_hash: None,
                        },
                    );
                }
                plan.unchanged.push(path);
            }
            Action::Export { create } => {
                let Some(bytes) = rendered else {
                    bail!("server returned 304 for {path} with no local file to compare");
                };
                plan.exports.push(Export {
                    expected_disk: disk.as_deref().map(state::sha256_hex),
                    path,
                    create,
                    bytes,
                    etag,
                    page_id: current.and_then(|page| page.id),
                    frontmatter_hash,
                });
            }
            Action::Import { create } => {
                let disk = disk.unwrap_or_default();
                if !create && current.is_none() {
                    // A 304 proved the server unchanged, but the import
                    // still needs the page's metadata keys and version id.
                    current = Some(full_page(api, run_args, &path).await?);
                }
                plan_import(
                    &mut plan,
                    path,
                    create,
                    disk,
                    base_is_old_export,
                    current.as_ref(),
                );
            }
            Action::Conflict if stateless_check && base.is_none() => plan.differs.push(path),
            Action::Conflict => {
                let reason = match (&disk, &rendered) {
                    (None, _) => "deleted in the repository and changed on the server since \
                                  the last sync"
                        .to_string(),
                    (Some(_), None) => "deleted on the server and changed in the repository \
                                        since the last sync"
                        .to_string(),
                    (Some(disk), Some(server)) => format!(
                        "changed in the repository and on the server since the last sync ({})",
                        sync::diff_summary(Some(disk), Some(server.as_bytes()))
                    ),
                };
                plan.refused.push(Refusal {
                    path,
                    reason: format!("{reason}; pass --prefer repo or --prefer server"),
                });
            }
            Action::DeleteOnServer => {
                let page = match current {
                    Some(page) => page,
                    None => full_page(api, run_args, &path).await?,
                };
                if (page.pinned || file_pin(&page) == Some(true))
                    && args.prefer != Some(Prefer::Repo)
                {
                    plan.refused.push(Refusal {
                        path,
                        reason: "deleted in the repository, but the server page is pinned; \
                                 pass --prefer repo to delete it anyway"
                            .to_string(),
                    });
                } else {
                    plan.server_deletes.push(ServerDelete {
                        path,
                        expected_page_id: page.id,
                    });
                }
            }
            Action::DeleteInRepo => {
                let Some(disk) = disk else {
                    bail!("cannot delete {path}: the file is already gone");
                };
                plan.file_deletes.push(FileDelete {
                    path,
                    expected_hash: state::sha256_hex(&disk),
                });
            }
            Action::DeletedOnServer => plan.notices.push((
                path,
                "deleted on the server; the file is kept (pass --propagate-deletes to delete it)",
            )),
            Action::DeletedInRepo => plan.notices.push((
                path,
                "deleted in the repository; the server page is kept (pass --propagate-deletes \
                 to delete it)",
            )),
            Action::GoneOnBothSides => plan.forget.push(path),
        }
    }
    let deletes = plan.deletes();
    if deletes > args.max_deletes {
        plan.batch_refusal = Some(format!(
            "{deletes} deletes exceed --max-deletes {}; nothing was written. Check the deletes \
             above, then raise --max-deletes if they are intended",
            args.max_deletes
        ));
    }
    Ok(plan)
}

/// The full page, for a decision a `304` cannot settle.
async fn full_page(api: &ApiClient, args: &RunArgs, path: &str) -> Result<ApiPage> {
    api.read_page(&args.workspace, &args.project, path, None)
        .await?
        .page
        .with_context(|| format!("server returned 304 for {path} without an ETag"))
}

// The API reads frontmatter from the wiki file. Its top-level pinned flag
// comes from the index, which can lag behind a file edit.
fn file_pin(page: &ApiPage) -> Option<bool> {
    page.frontmatter.get("pinned").and_then(Value::as_bool)
}

// The server's tag list, only when every entry is a string. Non-string tags
// stay rejected by the metadata guard below (#2893).
fn server_string_tags(frontmatter: &Value) -> Option<Vec<String>> {
    let items = frontmatter.get("tags")?.as_array()?;
    items
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn plan_import(
    plan: &mut Plan,
    path: String,
    create: bool,
    disk: Vec<u8>,
    base_is_old_export: bool,
    current: Option<&ApiPage>,
) {
    let server_tags = current.and_then(|page| server_string_tags(&page.frontmatter));
    let (mut meta, body) = match page_file::parse_with_existing_tags(&disk, server_tags.as_deref())
    {
        Ok(parsed) => parsed,
        Err(error) => {
            plan.refused.push(Refusal {
                path,
                reason: format!("cannot import: {error:#}"),
            });
            return;
        }
    };
    if let Some(page) = current {
        if !page.frontmatter.is_null() && !page.frontmatter.is_object() {
            plan.refused.push(Refusal {
                path,
                reason: "cannot import: a full write would replace the server page's scalar or \
                         list frontmatter; edit it through ai-memory instead"
                    .to_string(),
            });
            return;
        }
        let mut lost = keys_an_import_would_clear(&page.frontmatter);
        // Compare the server's own values. A pin or tier edited in Git
        // can still differ from a consistent server export.
        if file_pin(page).is_some_and(|pinned| pinned != page.pinned) {
            lost.push("pinned".to_owned());
        }
        if let Some(tier) = page.frontmatter.get("tier")
            && tier.as_str() != Some(page.tier.as_str())
        {
            lost.push("tier".to_owned());
        }
        if !lost.is_empty() {
            lost.sort();
            plan.refused.push(Refusal {
                path,
                reason: format!(
                    "cannot import: the server page carries metadata a write would clear \
                     ({}); edit it through ai-memory instead",
                    lost.join(", ")
                ),
            });
            return;
        }
        let default_type = imported_okf_type(&path);
        if let Some(okf_type) = page.frontmatter.get("type").and_then(Value::as_str)
            && !okf_type.trim().is_empty()
            && okf_type != default_type
        {
            plan.refused.push(Refusal {
                path,
                reason: format!(
                    "cannot import: a full write would replace OKF type {okf_type:?} with \
                     {default_type:?}; edit this page through ai-memory instead"
                ),
            });
            return;
        }
        // A file exported by an earlier build carries the server's derived title
        // as `title:`. Sending it back would pin the title. Only a base that
        // is that export proves the line was not typed in Git: a person who
        // adds `title:` sets an explicit title, even one equal to the heading.
        if base_is_old_export && meta.title.as_deref() == Some(&page.title) {
            meta.title = None;
        }
    }
    plan.imports.push(Import {
        path,
        create,
        meta,
        body,
        disk,
        expected_page_id: current.and_then(|page| page.id.clone()),
    });
}

/// Every `.md` file under the allowlisted families. A symlink or a path the
/// server could not hold is refused, never followed or guessed at.
fn local_pages(
    dest_root: &Path,
    families: &[String],
    refused: &mut Vec<Refusal>,
) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for family in families {
        let mut pending = vec![(dest_root.join(family), family.clone())];
        while let Some((dir, rel)) = pending.pop() {
            let meta = match fs::symlink_metadata(&dir) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(anyhow::Error::new(e))
                        .context(format!("cannot inspect {}", dir.display()));
                }
            };
            if meta.file_type().is_symlink() {
                refused.push(Refusal {
                    path: rel,
                    reason: "is a symlink; wikisync never follows one".to_string(),
                });
                continue;
            }
            if meta.is_file() {
                // A bare top-level page is its own family, which the server
                // side already honours through `family_of`; without this the
                // repository side of such a family is always empty.
                if rel.ends_with(".md") {
                    match paths::validate_page_path(&rel) {
                        Ok(()) => found.push(rel),
                        Err(error) => refused.push(Refusal {
                            path: rel,
                            reason: format!("cannot import: {error:#}"),
                        }),
                    }
                }
                continue;
            }
            if !meta.is_dir() {
                continue;
            }
            for entry in
                fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))?
            {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                // Hidden entries include this tool's own tmp files.
                if name.starts_with('.') {
                    continue;
                }
                let child_rel = format!("{rel}/{name}");
                let kind = entry.file_type()?;
                if kind.is_symlink() {
                    refused.push(Refusal {
                        path: child_rel,
                        reason: "is a symlink; wikisync never follows one".to_string(),
                    });
                } else if kind.is_dir() {
                    pending.push((entry.path(), child_rel));
                } else if name.ends_with(".md") {
                    match paths::validate_page_path(&child_rel) {
                        Ok(()) => found.push(child_rel),
                        Err(error) => refused.push(Refusal {
                            path: child_rel,
                            reason: format!("cannot import: {error:#}"),
                        }),
                    }
                }
                if found.len() > MAX_PAGES {
                    bail!("more than {MAX_PAGES} local pages; narrow --include");
                }
            }
        }
    }
    Ok(found)
}

/// Perform the imports, the exports, the server deletes, then the file
/// deletes, and save the state once. A page whose precondition no longer
/// holds is reported and skipped, keeping its old state entry; any other
/// failure stops the run, saving the state first so the pages already
/// written are not re-classified as conflicts on the next run.
async fn apply_plan(
    api: &ApiClient,
    mcp: &McpClient,
    args: &RunArgs,
    dest_root: &Path,
    old_state: &SyncState,
    plan: Plan,
) -> Result<Applied> {
    let mut new_state = old_state.clone();
    new_state.scope = Some(state::SyncScope::of(
        &args.server,
        &args.workspace,
        &args.project,
    ));
    new_state.pages.extend(plan.adopted);
    for path in &plan.forget {
        new_state.pages.remove(path);
    }
    let mut applied = Applied::default();
    let scope = Scope {
        workspace: &args.workspace,
        project: &args.project,
    };
    for import in &plan.imports {
        // The server checks its own version, but the repository may also
        // have changed while the plan was reading the remaining pages.
        match sync::read_disk(dest_root, &import.path) {
            Ok(Some(bytes)) if bytes == import.disk => {}
            Ok(_) => {
                report_local_change(&import.path);
                applied.raced.push(import.path.clone());
                continue;
            }
            Err(error) => {
                state::save(dest_root, &new_state)?;
                return Err(
                    error.context(format!("could not recheck {} before import", import.path))
                );
            }
        }
        let written = match write_import(mcp, &scope, import).await {
            Ok(written) => written,
            Err(error) if error.is::<PreconditionFailed>() => {
                report_race(&import.path, &error);
                applied.raced.push(import.path.clone());
                continue;
            }
            Err(error) => {
                state::save(dest_root, &new_state)?;
                return Err(error.context(format!(
                    "import of {} failed; the pages synced before it are recorded",
                    import.path
                )));
            }
        };
        // Record the import before the fallible readback so a retry knows
        // what the server accepted, even if it rendered different bytes.
        let entry = new_state
            .pages
            .entry(import.path.clone())
            .insert_entry(PageState {
                hash: state::sha256_hex(&import.disk),
                etag: None,
                page_id: written,
                frontmatter_hash: None,
                pending_readback: true,
                pending_export_hash: None,
            })
            .into_mut();
        match read_back_import(api, &scope, dest_root, import, entry).await {
            Ok(Rewrite::ServerChanged) => {
                report_race(
                    &import.path,
                    "the server accepted the import but the readback did not confirm that version",
                );
                applied.raced.push(import.path.clone());
            }
            Ok(Rewrite::Skipped) => {
                // The recorded server version lets the next run pick up the
                // newer local edit.
                report_local_change(&import.path);
                applied.raced.push(import.path.clone());
            }
            Ok(rewrite) => {
                applied.wrote_files |= rewrite == Rewrite::Wrote;
            }
            Err(error) => {
                // An unchanged page may export with different quoting than
                // the Git file. Compute the extra hash only on a failed read.
                let expected = page_file::render(&import.meta, &import.body);
                entry.pending_export_hash = Some(state::sha256_hex(expected.as_bytes()));
                state::save(dest_root, &new_state)?;
                return Err(error.context(format!(
                    "could not reconcile {} after import; the server accepted the write and the \
                     import is recorded for the next sync",
                    import.path
                )));
            }
        }
    }
    for export in &plan.exports {
        let wrote = match write_if_unchanged(
            dest_root,
            &export.path,
            export.expected_disk.as_deref(),
            export.bytes.as_bytes(),
        ) {
            Ok(wrote) => wrote,
            Err(error) => {
                state::save(dest_root, &new_state)?;
                return Err(error.context(format!(
                    "export of {} failed; the pages synced before it are recorded",
                    export.path
                )));
            }
        };
        if !wrote {
            report_local_change(&export.path);
            applied.raced.push(export.path.clone());
            continue;
        }
        applied.wrote_files = true;
        new_state.pages.insert(
            export.path.clone(),
            PageState {
                hash: state::sha256_hex(export.bytes.as_bytes()),
                etag: export.etag.clone(),
                page_id: export.page_id.clone(),
                frontmatter_hash: export.frontmatter_hash.clone(),
                pending_readback: false,
                pending_export_hash: None,
            },
        );
    }
    for delete in &plan.server_deletes {
        match delete_server_page(mcp, &scope, dest_root, delete).await {
            Ok(true) => {
                new_state.pages.remove(&delete.path);
            }
            Ok(false) => {
                report_local_change(&delete.path);
                applied.raced.push(delete.path.clone());
            }
            Err(error) if error.is::<PreconditionFailed>() => {
                report_race(&delete.path, &error);
                applied.raced.push(delete.path.clone());
            }
            Err(error) => {
                state::save(dest_root, &new_state)?;
                return Err(error.context(format!(
                    "delete of server page {} failed; the pages synced before it are recorded",
                    delete.path
                )));
            }
        }
    }
    // A page absent during planning may have reappeared during apply.
    let current_server_paths = if plan.file_deletes.is_empty() {
        BTreeSet::new()
    } else {
        match api.list_pages(scope.workspace, scope.project).await {
            Ok(pages) => pages.into_iter().map(|page| page.path).collect(),
            Err(error) => {
                state::save(dest_root, &new_state)?;
                return Err(error.context(
                    "could not recheck repository deletions after recording completed changes",
                ));
            }
        }
    };
    for delete in &plan.file_deletes {
        if current_server_paths.contains(&delete.path) {
            report_race(&delete.path, "page reappeared on the server");
            applied.raced.push(delete.path.clone());
            continue;
        }
        match delete_file(dest_root, delete) {
            Ok(true) => {
                new_state.pages.remove(&delete.path);
                applied.deleted_files.push(delete.path.clone());
            }
            Ok(false) => {
                report_local_change(&delete.path);
                applied.raced.push(delete.path.clone());
            }
            Err(error) => {
                state::save(dest_root, &new_state)?;
                return Err(error.context(format!(
                    "delete of {} failed; the pages synced before it are recorded",
                    delete.path
                )));
            }
        }
    }
    state::save(dest_root, &new_state)?;
    Ok(applied)
}

fn report_local_change(path: &str) {
    report_race(path, "changed in the repository during this run");
}

fn report_race(path: &str, reason: impl std::fmt::Display) {
    // The final error names every skipped page. Losing this progress line
    // must not interrupt the remaining writes or the state save.
    let _ = writeln!(
        io::stdout().lock(),
        "  {:<9} {path} — {reason}; left for the next sync",
        "CHANGED"
    );
}

/// A planned server deletion depends on the repository file still being
/// absent. Recheck immediately before the request, without reading a recreated
/// file's content; the server separately guards its own version.
async fn delete_server_page(
    mcp: &McpClient,
    scope: &Scope<'_>,
    dest_root: &Path,
    delete: &ServerDelete,
) -> Result<bool> {
    let target = paths::secure_join(dest_root, &delete.path)?;
    match fs::symlink_metadata(&target) {
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(anyhow::Error::new(error))
                .context(format!("cannot inspect {}", target.display()));
        }
    }
    let expected = delete
        .expected_page_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!(mcp::server_too_old()))?;
    mcp.delete_page(scope, &delete.path, expected).await?;
    Ok(true)
}

/// Delete one repository file through the same confinement as every write:
/// a validated path, no symlinked component, a regular file. The file must
/// still be the bytes the plan classified; returns `false` when it is not.
fn delete_file(dest_root: &Path, delete: &FileDelete) -> Result<bool> {
    let target = paths::secure_join(dest_root, &delete.path)?;
    let meta = fs::symlink_metadata(&target)
        .with_context(|| format!("cannot inspect {}", target.display()))?;
    if !meta.is_file() {
        bail!(
            "{} is not a regular file; refusing to delete it",
            target.display()
        );
    }
    let bytes = fs::read(&target).with_context(|| format!("cannot read {}", target.display()))?;
    if state::sha256_hex(&bytes) != delete.expected_hash {
        return Ok(false);
    }
    fs::remove_file(&target).with_context(|| format!("cannot delete {}", target.display()))?;
    Ok(true)
}

/// What an import did to its repository file after the server write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rewrite {
    /// The server stored the file's bytes; the file is untouched.
    None,
    /// The server stored something else (the sanitizer redacting a secret,
    /// for example), and the file now holds what the server stored.
    Wrote,
    /// The server stored something else, but the file was edited after the
    /// plan read it, so the edit was kept and not overwritten.
    Skipped,
    /// The server no longer reports the version it acknowledged.
    ServerChanged,
}

async fn write_import(
    mcp: &McpClient,
    scope: &Scope<'_>,
    import: &Import,
) -> Result<Option<String>> {
    let precondition = match (&import.expected_page_id, import.create) {
        (_, true) => Precondition::Absent,
        (Some(expected), false) => Precondition::Latest(expected),
        (None, false) => bail!(mcp::server_too_old()),
    };
    mcp.write_page(
        scope,
        &import.path,
        &import.meta,
        &import.body,
        precondition,
    )
    .await
}

/// Record the canonical server version and report whether the repository
/// file was rewritten.
async fn read_back_import(
    api: &ApiClient,
    scope: &Scope<'_>,
    dest_root: &Path,
    import: &Import,
    entry: &mut PageState,
) -> Result<Rewrite> {
    let read = api
        .read_page(scope.workspace, scope.project, &import.path, None)
        .await?;
    let page = read.page.with_context(|| {
        format!(
            "server returned no body for {} after the write",
            import.path
        )
    })?;
    if entry.page_id.is_some() && page.id != entry.page_id {
        // Another write landed between ours and this read. Record the file
        // as what this run wrote, so the next run exports the newer version
        // instead of mistaking it for this import's rendering.
        return Ok(Rewrite::ServerChanged);
    }
    let rendered = sync::render_page(&page)?;
    let rewrite = if rendered.as_bytes() == import.disk.as_slice() {
        Rewrite::None
    } else if write_if_unchanged(
        dest_root,
        &import.path,
        Some(&entry.hash),
        rendered.as_bytes(),
    )? {
        Rewrite::Wrote
    } else {
        Rewrite::Skipped
    };
    *entry = PageState {
        hash: state::sha256_hex(rendered.as_bytes()),
        etag: read.etag,
        frontmatter_hash: Some(sync::hash_frontmatter(&page)),
        page_id: page.id,
        pending_readback: false,
        pending_export_hash: None,
    };
    Ok(rewrite)
}

fn print_git_rm_hint(args: &RunArgs, deleted: &[String]) -> Result<()> {
    let dest = args.dest.to_string_lossy();
    let files: Vec<String> = deleted
        .iter()
        .map(|path| paths::posix_shell_quote(&format!("{dest}/{path}")))
        .collect();
    sync::finish_report(writeln!(
        io::stdout().lock(),
        "this tool never runs git; to commit the deletes you may run (POSIX sh / Git Bash):\
         \n  git --literal-pathspecs rm --quiet --ignore-unmatch -- {}",
        files.join(" ")
    ))
}

fn print_plan(args: &RunArgs, families: &[String], plan: &Plan, mode: SyncMode) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "ai-memory-wikisync sync: {}/{} <-> {}",
        args.workspace,
        args.project,
        args.dest.display()
    )?;
    writeln!(out, "  allowlist: {}", families.join(", "))?;
    for import in &plan.imports {
        let kind = if import.create { "create" } else { "update" };
        writeln!(
            out,
            "  {:<9} {} (repo -> server, {kind})",
            "import", import.path
        )?;
    }
    for export in &plan.exports {
        let kind = if export.create { "create" } else { "update" };
        writeln!(
            out,
            "  {:<9} {} (server -> repo, {kind})",
            "export", export.path
        )?;
    }
    for delete in &plan.server_deletes {
        writeln!(
            out,
            "  {:<9} {} (server page; deleted in the repository)",
            "delete", delete.path
        )?;
    }
    for delete in &plan.file_deletes {
        writeln!(
            out,
            "  {:<9} {} (repository file; deleted on the server)",
            "delete", delete.path
        )?;
    }
    for path in &plan.unchanged {
        writeln!(out, "  {:<9} {path}", "unchanged")?;
    }
    for path in &plan.differs {
        writeln!(
            out,
            "  {:<9} {path} (no sync state to say which side changed)",
            "differs"
        )?;
    }
    for (path, notice) in &plan.notices {
        writeln!(out, "  {:<9} {path} — {notice}", "notice")?;
    }
    for refusal in &plan.refused {
        writeln!(
            out,
            "  {:<9} {} — {}",
            "REFUSED", refusal.path, refusal.reason
        )?;
    }
    if let Some(reason) = &plan.batch_refusal {
        writeln!(out, "  {:<9} {reason}", "REFUSED")?;
    }
    writeln!(
        out,
        "  sync: {} import, {} export, {} delete, {} unchanged, {} notice, {} refused",
        plan.imports.len(),
        plan.exports.len(),
        plan.deletes(),
        plan.unchanged.len(),
        plan.notices.len(),
        plan.refused.len() + usize::from(plan.batch_refusal.is_some())
    )?;
    match mode {
        SyncMode::DryRun => writeln!(out, "  dry run: nothing was written (pass --apply to sync)")?,
        SyncMode::Check => {
            let verdict = match plan.outcome().status() {
                CheckStatus::InSync => "in sync",
                CheckStatus::Drift => "drift: changes are pending",
                CheckStatus::Blocked => "blocked: conflicts or refusals need a decision",
            };
            writeln!(out, "  check: {verdict} (nothing was written)")?;
        }
        SyncMode::Apply => {}
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base(bytes: &[u8]) -> PageState {
        PageState {
            frontmatter_hash: None,
            hash: state::sha256_hex(bytes),
            etag: Some("\"e\"".to_string()),
            page_id: Some("v1".to_string()),
            pending_readback: false,
            pending_export_hash: None,
        }
    }

    fn policy(prefer: Option<Prefer>, propagate_deletes: bool) -> Policy {
        Policy {
            prefer,
            propagate_deletes,
        }
    }

    const PREFERENCES: [Option<Prefer>; 3] = [None, Some(Prefer::Repo), Some(Prefer::Server)];

    /// An export or an import's normalising rewrite replaces a repository
    /// file only while it is still the file the plan classified. A local edit
    /// made after planning survives, and no write happens; controls: the
    /// planned bytes are replaced, and a planned-absent file is created.
    #[test]
    fn a_write_never_replaces_a_file_edited_after_the_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        sync::atomic_write(&root, "_rules/a.md", b"planned").unwrap();
        let planned = state::sha256_hex(b"planned");

        // The operator saves an edit between planning and applying.
        sync::atomic_write(&root, "_rules/a.md", b"local edit").unwrap();
        assert!(!write_if_unchanged(&root, "_rules/a.md", Some(&planned), b"server").unwrap());
        assert_eq!(fs::read(root.join("_rules/a.md")).unwrap(), b"local edit");

        // A file that appeared where the plan saw none is not overwritten.
        sync::atomic_write(&root, "_rules/new.md", b"appeared").unwrap();
        assert!(!write_if_unchanged(&root, "_rules/new.md", None, b"server").unwrap());
        assert_eq!(fs::read(root.join("_rules/new.md")).unwrap(), b"appeared");

        // Controls.
        let edit = state::sha256_hex(b"local edit");
        assert!(write_if_unchanged(&root, "_rules/a.md", Some(&edit), b"server").unwrap());
        assert_eq!(fs::read(root.join("_rules/a.md")).unwrap(), b"server");
        assert!(write_if_unchanged(&root, "_rules/b.md", None, b"server").unwrap());
        assert_eq!(fs::read(root.join("_rules/b.md")).unwrap(), b"server");
    }

    #[test]
    fn local_pages_finds_a_top_level_page_family() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        sync::atomic_write(&root, "README.md", b"---\n---\nbody").unwrap();
        sync::atomic_write(&root, "decisions/0001-a.md", b"---\n---\nbody").unwrap();
        fs::write(root.join("notes.txt"), b"not a page").unwrap();

        let mut refused = Vec::new();
        let refusals = |refused: &[Refusal]| {
            refused
                .iter()
                .map(|refusal| refusal.path.clone())
                .collect::<Vec<_>>()
        };
        let found = local_pages(&root, &["README.md".to_string()], &mut refused).unwrap();
        assert_eq!(found, vec!["README.md".to_string()]);
        assert!(refused.is_empty(), "{:?}", refusals(&refused));

        // Controls: a directory family still walks, a non-`.md` top-level
        // file is not a page, and an unnamed family contributes nothing.
        let found = local_pages(&root, &["decisions".to_string()], &mut refused).unwrap();
        assert_eq!(found, vec!["decisions/0001-a.md".to_string()]);
        let found = local_pages(&root, &["notes.txt".to_string()], &mut refused).unwrap();
        assert!(found.is_empty(), "{found:?}");
        let found = local_pages(&root, &["absent.md".to_string()], &mut refused).unwrap();
        assert!(found.is_empty(), "{found:?}");
        assert!(refused.is_empty(), "{:?}", refusals(&refused));

        // Such a page, absent from the server and from state, is an import.
        assert_eq!(
            decide(
                Some(b"---\n---\nbody"),
                None,
                ServerSide::Absent,
                Policy::default()
            ),
            Action::Import { create: true }
        );
    }

    #[test]
    fn decide_three_way_matrix() {
        let old = b"old".as_slice();
        let repo = b"repo edit".as_slice();
        let server = b"server edit".as_slice();
        let rendered = |bytes| ServerSide::Rendered(bytes, None);
        let none = Policy::default();

        // One side changed: the other side follows.
        assert_eq!(
            decide(Some(old), Some(&base(old)), rendered(server), none),
            Action::Export { create: false }
        );
        assert_eq!(
            decide(Some(repo), Some(&base(old)), rendered(old), none),
            Action::Import { create: false }
        );
        assert_eq!(
            decide(Some(repo), Some(&base(old)), ServerSide::NotModified, none),
            Action::Import { create: false }
        );
        assert_eq!(
            decide(Some(old), Some(&base(old)), ServerSide::NotModified, none),
            Action::Unchanged
        );

        // Both changed: a conflict, unless --prefer picks a side.
        assert_eq!(
            decide(Some(repo), Some(&base(old)), rendered(server), none),
            Action::Conflict
        );
        assert_eq!(
            decide(
                Some(repo),
                Some(&base(old)),
                rendered(server),
                policy(Some(Prefer::Repo), false)
            ),
            Action::Import { create: false }
        );
        assert_eq!(
            decide(
                Some(repo),
                Some(&base(old)),
                rendered(server),
                policy(Some(Prefer::Server), false)
            ),
            Action::Export { create: false }
        );
        // Both changed to the same bytes: nothing to do.
        assert_eq!(
            decide(Some(server), Some(&base(old)), rendered(server), none),
            Action::Unchanged
        );

        // A file with no base that differs from the server is a conflict
        // too: nothing says which side is newer.
        assert_eq!(
            decide(Some(repo), None, rendered(server), none),
            Action::Conflict
        );
        assert_eq!(
            decide(Some(server), None, rendered(server), none),
            Action::Unchanged
        );

        // Creates come from whichever side has the page.
        assert_eq!(
            decide(None, None, rendered(server), none),
            Action::Export { create: true }
        );
        assert_eq!(
            decide(Some(repo), None, ServerSide::Absent, none),
            Action::Import { create: true }
        );
    }

    /// A newer build can render an unchanged page differently, such as
    /// dropping a derived `title:`. Only an exact match against the old
    /// rendering and an unchanged version id permit the import.
    #[test]
    fn a_known_old_export_can_change_rendering_without_a_conflict() {
        let old = b"---\ntitle: \"DB\"\n---\n# DB\n".as_slice();
        let rerendered = b"---\n---\n# DB\n".as_slice();
        let repo = b"---\ntitle: \"DB\"\n---\n# Database\n".as_slice();
        let none = Policy::default();
        assert_eq!(
            decide_with_legacy_export(
                Some(repo),
                Some(&base(old)),
                ServerSide::Rendered(rerendered, Some("v1")),
                none,
                true,
                None,
            ),
            Action::Import { create: false }
        );
        assert_eq!(
            decide(
                Some(old),
                Some(&base(old)),
                ServerSide::Rendered(rerendered, Some("v1")),
                none
            ),
            Action::Export { create: false }
        );
        assert_eq!(
            decide_with_legacy_export(
                Some(repo),
                Some(&base(old)),
                ServerSide::Rendered(rerendered, Some("v2")),
                none,
                true,
                None,
            ),
            Action::Conflict
        );
    }

    /// The index can report the old version id after the wiki file changed.
    /// Without a known old export, different bytes under that id are a
    /// server edit: neither a repository edit nor a repository delete may
    /// replace it. Control: the bytes the last sync saw still import.
    #[test]
    fn an_unchanged_version_id_does_not_hide_a_wiki_edit() {
        let synced = b"---\n---\n# DB\nUse Postgres.\n".as_slice();
        let wiki_edit = b"---\n---\n# DB\nUse SQLite.\n".as_slice();
        let repo = b"---\n---\n# DB\nUse MySQL.\n".as_slice();
        let deletes = Policy {
            propagate_deletes: true,
            ..Policy::default()
        };
        let lagging = ServerSide::Rendered(wiki_edit, Some("v1"));
        assert_eq!(
            decide(Some(repo), Some(&base(synced)), lagging, deletes),
            Action::Conflict
        );
        assert_eq!(
            decide(None, Some(&base(synced)), lagging, deletes),
            Action::Conflict
        );
        let unchanged = ServerSide::Rendered(synced, Some("v1"));
        assert_eq!(
            decide(Some(repo), Some(&base(synced)), unchanged, deletes),
            Action::Import { create: false }
        );
        assert_eq!(
            decide(None, Some(&base(synced)), unchanged, deletes),
            Action::DeleteOnServer
        );
    }

    #[test]
    fn an_older_pending_import_needs_matching_bytes_as_well_as_the_id() {
        let pending = PageState {
            etag: None,
            pending_readback: true,
            ..base(b"submitted")
        };
        for (body, expected) in [
            (b"submitted".as_slice(), Action::Import { create: false }),
            (b"wiki edit".as_slice(), Action::Conflict),
        ] {
            assert_eq!(
                decide(
                    Some(b"new repo edit"),
                    Some(&pending),
                    ServerSide::Rendered(body, Some("v1")),
                    Policy::default(),
                ),
                expected
            );
        }
    }

    #[test]
    fn a_pending_import_requires_both_version_ids_to_accept_a_new_repo_edit() {
        let submitted = b"submitted file";
        let disk = b"new repo edit";
        for (written, current) in [(None, None), (Some("v1"), None), (None, Some("v1"))] {
            let baseline = PageState {
                etag: None,
                page_id: written.map(str::to_owned),
                pending_readback: true,
                ..base(submitted)
            };
            assert_eq!(
                decide(
                    Some(disk),
                    Some(&baseline),
                    ServerSide::Rendered(submitted, current),
                    Policy::default(),
                ),
                Action::Conflict
            );
        }
    }

    #[test]
    fn deletes_are_only_reported_without_the_flag() {
        let old = b"old".as_slice();
        let repo = b"repo edit".as_slice();
        let server = b"server edit".as_slice();
        for prefer in PREFERENCES {
            let off = policy(prefer, false);
            for disk in [old, repo] {
                assert_eq!(
                    decide(Some(disk), Some(&base(old)), ServerSide::Absent, off),
                    Action::DeletedOnServer
                );
            }
            for server in [old, server] {
                assert_eq!(
                    decide(
                        None,
                        Some(&base(old)),
                        ServerSide::Rendered(server, None),
                        off
                    ),
                    Action::DeletedInRepo
                );
            }
            assert_eq!(
                decide(None, Some(&base(old)), ServerSide::NotModified, off),
                Action::DeletedInRepo
            );
            assert_eq!(
                decide(None, Some(&base(old)), ServerSide::Absent, off),
                Action::GoneOnBothSides
            );
        }
    }

    #[test]
    fn deletes_propagate_only_from_an_unchanged_side() {
        let old = b"old".as_slice();
        let repo = b"repo edit".as_slice();
        let server = b"server edit".as_slice();
        for prefer in PREFERENCES {
            let on = policy(prefer, true);
            // The other side is unchanged since the last sync: delete it,
            // whatever --prefer says, including with a legacy baseline.
            for page_id in [Some("v1".to_string()), None] {
                let baseline = PageState {
                    page_id,
                    ..base(old)
                };
                assert_eq!(
                    decide(
                        None,
                        Some(&baseline),
                        ServerSide::Rendered(old, Some("v1")),
                        on
                    ),
                    Action::DeleteOnServer
                );
            }
            assert_eq!(
                decide(None, Some(&base(old)), ServerSide::NotModified, on),
                Action::DeleteOnServer
            );
            assert_eq!(
                decide(Some(old), Some(&base(old)), ServerSide::Absent, on),
                Action::DeleteInRepo
            );
            assert_eq!(
                decide(None, Some(&base(old)), ServerSide::Absent, on),
                Action::GoneOnBothSides
            );
            // Never synced: nothing was deleted, the page is new.
            assert_eq!(
                decide(Some(repo), None, ServerSide::Absent, on),
                Action::Import { create: true }
            );
            assert_eq!(
                decide(None, None, ServerSide::Rendered(server, None), on),
                Action::Export { create: true }
            );
        }

        // Deleted on one side, changed on the other: a conflict until a
        // side is preferred.
        let repo_deleted = |prefer| {
            decide(
                None,
                Some(&base(old)),
                ServerSide::Rendered(server, None),
                policy(prefer, true),
            )
        };
        assert_eq!(repo_deleted(None), Action::Conflict);
        assert_eq!(repo_deleted(Some(Prefer::Repo)), Action::DeleteOnServer);
        assert_eq!(
            repo_deleted(Some(Prefer::Server)),
            Action::Export { create: true }
        );
        let server_deleted = |prefer| {
            decide(
                Some(repo),
                Some(&base(old)),
                ServerSide::Absent,
                policy(prefer, true),
            )
        };
        assert_eq!(server_deleted(None), Action::Conflict);
        assert_eq!(
            server_deleted(Some(Prefer::Repo)),
            Action::Import { create: true }
        );
        assert_eq!(server_deleted(Some(Prefer::Server)), Action::DeleteInRepo);
    }

    #[test]
    fn check_status_ranks_refusals_over_drift() {
        let outcome = |pending, blocked| Outcome { pending, blocked }.status();
        assert_eq!(outcome(0, false), CheckStatus::InSync);
        assert_eq!(outcome(2, false), CheckStatus::Drift);
        assert_eq!(outcome(0, true), CheckStatus::Blocked);
        assert_eq!(outcome(2, true), CheckStatus::Blocked);
    }

    #[test]
    fn metadata_an_import_would_clear_is_named() {
        let written_by_mcp = json!({
            "title": "T", "tier": "semantic", "pinned": true, "tags": ["a"],
            "type": "Rule", "generated": {"by": "x"}, "last_modified_by": "u"
        });
        assert!(keys_an_import_would_clear(&written_by_mcp).is_empty());
        let consolidated = json!({"title": "T", "summary": "s", "sources": [], "kind": "k"});
        assert_eq!(
            keys_an_import_would_clear(&consolidated),
            vec!["kind", "sources", "summary"]
        );
        assert!(keys_an_import_would_clear(&json!({"tags": null})).is_empty());
        assert!(keys_an_import_would_clear(&json!({"tags": []})).is_empty());
        assert_eq!(
            keys_an_import_would_clear(&json!({"tags": ["db", 2026], "summary": "s"})),
            vec!["summary", "tags"]
        );
        assert_eq!(
            keys_an_import_would_clear(&json!({"type": ["Decision", "ADR"], "title": 2026})),
            vec!["title", "type"]
        );
        assert!(keys_an_import_would_clear(&json!({"type": null, "title": null})).is_empty());
        for pinned in [json!(1), json!("true")] {
            assert_eq!(
                keys_an_import_would_clear(&json!({"pinned": pinned})),
                vec!["pinned"]
            );
        }
        assert!(keys_an_import_would_clear(&json!({"pinned": false})).is_empty());
        assert!(keys_an_import_would_clear(&json!({"pinned": null})).is_empty());
        assert!(keys_an_import_would_clear(&json!(null)).is_empty());
    }
}
