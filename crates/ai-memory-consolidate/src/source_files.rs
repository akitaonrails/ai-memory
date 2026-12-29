//! Zero-LLM `git2` repository checks for page `source_files` references.
//!
//! Supports both local library callers (`inspect_source_files_in_repo`) and
//! thin client commands (`ai-memory lint`, `ai-memory check-diff`) running in a
//! checkout that may talk to a local or remote Docker server.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use ai_memory_core::MAX_PAGE_SOURCE_PATH_LEN;
use ai_memory_store::PageWithSourceFiles;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// `GIT_IDXENTRY_SKIP_WORKTREE` extended index flag (sparse checkout).
const GIT_IDXENTRY_SKIP_WORKTREE: u16 = 0x4000;

/// How a page's `source_files` entry drifted relative to the repository.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CodeStaleStatus {
    /// The referenced file is absent from the checkout (or `HEAD` in a bare repository).
    Missing,
    /// The file's content hash differs from the blob at its recorded commit.
    Modified,
}

/// One `source_files` entry that drifted in a git checkout.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct CodeStaleDrift {
    /// Wiki path of the page holding the `source_files` entry.
    pub page_path: String,
    /// Repository-relative file path from `source_files[].path`.
    pub source_file: String,
    /// Commit prefix/hash from `source_files[].commit`.
    pub recorded_commit: String,
    /// Drift classification (`missing` or `modified`).
    pub status: CodeStaleStatus,
}

/// Errors raised while computing changed repository paths for `check-diff`.
#[derive(Debug, Error)]
pub enum RepoDiffError {
    /// `repo_root` is not inside a git repository.
    #[error("not a git repository: {}", .0.display())]
    NotAGitRepository(PathBuf),
    /// The caller's `--base` revision could not be resolved to a tree.
    #[error("invalid git revision `{rev}`: {detail}")]
    InvalidRevision {
        /// Revision string supplied by the caller.
        rev: String,
        /// Underlying git resolution message.
        detail: String,
    },
    /// Underlying `git2` error.
    #[error(transparent)]
    Git(#[from] git2::Error),
}

/// Whether `start` lies inside a discoverable git repository.
#[must_use]
pub fn has_git_repository(start: &Path) -> bool {
    git2::Repository::discover(start).is_ok()
}

fn is_safe_repo_rel_path(rel_path: &str) -> bool {
    !rel_path.is_empty()
        && rel_path.chars().take(MAX_PAGE_SOURCE_PATH_LEN + 1).count() <= MAX_PAGE_SOURCE_PATH_LEN
        && !rel_path.chars().any(char::is_control)
        && !rel_path.contains('\\')
        && !rel_path
            .split('/')
            .any(|seg| matches!(seg, "" | "." | ".."))
}

fn is_valid_commit_hex(commit: &str) -> bool {
    (7..=64).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Diff options that never write refreshed stat data back to the index.
/// libgit2 2.0 refreshes stale entries by default, which would take
/// `index.lock` in the user's own checkout during a read-only inspection.
fn read_only_diff() -> git2::DiffOptions {
    let mut opts = git2::DiffOptions::new();
    opts.update_index(false);
    opts
}

/// Compute the Git blob OID of `file_path` (`rel_path` inside `repo`) after
/// applying Git's clean (`GIT_FILTER_TO_ODB`) conversions (`core.autocrlf`,
/// `.gitattributes` `text` / `eol`, etc.) in memory without mutating the index
/// or object database.
fn workdir_filtered_blob_oid(
    repo: &git2::Repository,
    index: Option<&git2::Index>,
    recorded_tree: &git2::Tree<'_>,
    rel_path: &str,
    file_path: &Path,
) -> Option<git2::Oid> {
    let mut opts = git2::DiffOptions::new();
    opts.pathspec(rel_path)
        .ok()?
        .disable_pathspec_match(true)
        .include_untracked(true)
        .include_ignored(true)
        .show_binary(true)
        .update_index(false);
    // Keep the index fast path for ordinary tracked files. An untracked copy
    // has no index blob to normalize against, and assume-unchanged or
    // skip-worktree can hide edits to a file that is present on disk.
    let target = Path::new(rel_path);
    let entry = index
        .and_then(|idx| idx.get_path(target, 0))
        .filter(|entry| {
            entry.flags & git2::IndexEntryFlag::VALID.bits() == 0
                && entry.flags_extended & GIT_IDXENTRY_SKIP_WORKTREE == 0
        });
    let diff = if entry.is_some() {
        repo.diff_index_to_workdir(index, Some(&mut opts))
    } else {
        repo.diff_tree_to_workdir(Some(recorded_tree), Some(&mut opts))
    };
    let Ok(diff) = diff else {
        return git2::Oid::hash_file(git2::ObjectType::Blob, file_path).ok();
    };
    if diff.deltas().len() == 0 {
        return entry
            .map(|e| e.id)
            .or_else(|| recorded_tree.get_path(target).ok().map(|e| e.id()))
            .or_else(|| git2::Oid::hash_file(git2::ObjectType::Blob, file_path).ok());
    }
    for idx in 0..diff.deltas().len() {
        let Some(delta) = diff.get_delta(idx) else {
            continue;
        };
        if delta.status() == git2::Delta::Deleted {
            continue;
        }
        if delta.new_file().path() != Some(target) {
            continue;
        }
        let mut id = delta.new_file().id();
        if id.is_zero() {
            let _ = git2::Patch::from_diff(&diff, idx);
            if let Some(refreshed) = diff.get_delta(idx) {
                id = refreshed.new_file().id();
            }
        }
        if !id.is_zero() {
            return Some(id);
        }
    }
    git2::Oid::hash_file(git2::ObjectType::Blob, file_path).ok()
}

/// Inspect `pages` against the git repository discovered from `repo_root` and
/// return every `source_files` entry whose file is missing or modified since
/// its recorded commit.
///
/// Unknown commits (for example in a shallow clone) are skipped without false
/// positives. Returns an empty vector if `repo_root` is not inside a git
/// repository or `pages` is empty.
#[must_use]
pub fn inspect_source_files_in_repo(
    repo_root: &Path,
    pages: &[PageWithSourceFiles],
) -> Vec<CodeStaleDrift> {
    if pages.is_empty() {
        return Vec::new();
    }
    let Ok(repo) = git2::Repository::discover(repo_root) else {
        return Vec::new();
    };
    let workdir = repo.workdir().map(Path::to_path_buf);
    let canon_workdir = workdir.as_deref().and_then(|wd| wd.canonicalize().ok());
    let head_tree = repo.head().ok().and_then(|h| h.peel_to_tree().ok());
    let index = repo.index().ok();

    let mut drifts = Vec::new();
    for page in pages {
        for sf in &page.source_files {
            let rel_path = sf.path.trim();
            let recorded_rev = sf.commit.trim().to_ascii_lowercase();
            if !is_safe_repo_rel_path(rel_path) || !is_valid_commit_hex(&recorded_rev) {
                continue;
            }

            let Ok(recorded_obj) = repo.revparse_single(&recorded_rev) else {
                // Shallow clone or unfetched revision: skip without false positive.
                continue;
            };
            let Ok(recorded_tree) = recorded_obj.peel_to_tree() else {
                continue;
            };

            // `git rm` removes the index entry as well as the file. Only a
            // skip-worktree entry justifies falling back to `HEAD` when a
            // worktree path is absent or replaced by a directory/non-directory
            // ancestor and the index is readable.
            let missing_unless_sparse = || {
                index.as_ref().is_some_and(|idx| {
                    idx.get_path(Path::new(rel_path), 0)
                        .is_none_or(|entry| entry.flags_extended & GIT_IDXENTRY_SKIP_WORKTREE == 0)
                })
            };
            let mut workdir_missing = false;
            let workdir_oid = workdir.as_deref().and_then(|wd| {
                let file_path = rel_path.split('/').fold(wd.to_path_buf(), |mut acc, seg| {
                    acc.push(seg);
                    acc
                });
                match std::fs::symlink_metadata(&file_path) {
                    Ok(meta) if meta.file_type().is_dir() => {
                        workdir_missing = missing_unless_sparse();
                        None
                    }
                    Ok(meta) => {
                        if !meta.file_type().is_file() {
                            return None;
                        }
                        if let Some(canon_wd) = canon_workdir.as_deref() {
                            let canon_file = file_path.canonicalize().ok()?;
                            if !canon_file.starts_with(canon_wd) {
                                return None;
                            }
                        }
                        workdir_filtered_blob_oid(
                            &repo,
                            index.as_ref(),
                            &recorded_tree,
                            rel_path,
                            &file_path,
                        )
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        workdir_missing = missing_unless_sparse();
                        None
                    }
                    Err(_) => None,
                }
            });

            let head_oid = head_tree
                .as_ref()
                .and_then(|tree| tree.get_path(Path::new(rel_path)).ok())
                .filter(|entry| entry.kind() == Some(git2::ObjectType::Blob))
                .map(|entry| entry.id());

            let current_oid = if workdir_missing {
                None
            } else {
                workdir_oid.or(head_oid)
            };

            let Some(cur_oid) = current_oid else {
                drifts.push(CodeStaleDrift {
                    page_path: page.path.clone(),
                    source_file: rel_path.to_owned(),
                    recorded_commit: recorded_rev,
                    status: CodeStaleStatus::Missing,
                });
                continue;
            };

            let recorded_oid = recorded_tree
                .get_path(Path::new(rel_path))
                .ok()
                .filter(|entry| entry.kind() == Some(git2::ObjectType::Blob))
                .map(|entry| entry.id());

            if recorded_oid != Some(cur_oid) {
                drifts.push(CodeStaleDrift {
                    page_path: page.path.clone(),
                    source_file: rel_path.to_owned(),
                    recorded_commit: recorded_rev,
                    status: CodeStaleStatus::Modified,
                });
            }
        }
    }

    drifts.sort();
    drifts.dedup_by(|a, b| {
        a.page_path == b.page_path
            && a.source_file == b.source_file
            && a.recorded_commit == b.recorded_commit
    });
    drifts
}

fn normalize_diff_path(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(seg) => {
                let seg = seg.to_str()?;
                if seg.is_empty() {
                    return None;
                }
                parts.push(seg);
            }
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn collect_diff_paths(diff: &git2::Diff<'_>, out: &mut BTreeSet<String>) {
    for delta in diff.deltas() {
        for path in [delta.old_file().path(), delta.new_file().path()]
            .into_iter()
            .flatten()
        {
            if let Some(rel) = normalize_diff_path(path) {
                out.insert(rel);
            }
        }
    }
}

/// Return sorted, deduplicated repo-relative paths changed in the repository
/// discovered from `repo_root`.
///
/// * A single revision is compared against the working tree + index (or the
///   `HEAD` tree for a bare repository).
/// * `from..to` compares the two revision trees. `from...to` compares their
///   merge base against `to`.
/// * When `base_rev` is `None`, diffs `HEAD` tree against the working tree +
///   index, falling back to `HEAD~1..HEAD` when the working tree + index is
///   clean and `HEAD` has a parent commit.
///
/// # Errors
/// Returns [`RepoDiffError`] if `repo_root` is not inside a git repository,
/// `base_rev` cannot be resolved, or `git2` fails to compute the diff.
pub fn changed_files_in_repo(
    repo_root: &Path,
    base_rev: Option<&str>,
) -> Result<Vec<String>, RepoDiffError> {
    let repo = git2::Repository::discover(repo_root)
        .map_err(|_| RepoDiffError::NotAGitRepository(repo_root.to_path_buf()))?;
    let mut changed = BTreeSet::new();

    if let Some(raw_base) = base_rev {
        let spec = raw_base.trim();
        if spec.is_empty() {
            return Err(RepoDiffError::InvalidRevision {
                rev: raw_base.to_owned(),
                detail: "revision must not be empty".into(),
            });
        }
        if spec.contains("..") {
            let invalid_revision = |error: git2::Error| RepoDiffError::InvalidRevision {
                rev: spec.to_owned(),
                detail: error.message().to_owned(),
            };
            let revspec = repo.revparse(spec).map_err(invalid_revision)?;
            let from = revspec
                .from()
                .ok_or_else(|| RepoDiffError::InvalidRevision {
                    rev: spec.to_owned(),
                    detail: "missing range start".into(),
                })?;
            let to = revspec.to().ok_or_else(|| RepoDiffError::InvalidRevision {
                rev: spec.to_owned(),
                detail: "missing range end".into(),
            })?;
            let (from_tree, to_tree) = if revspec.mode().is_merge_base() {
                let from = from.peel_to_commit().map_err(invalid_revision)?;
                let to = to.peel_to_commit().map_err(invalid_revision)?;
                let base = repo
                    .merge_base(from.id(), to.id())
                    .map_err(invalid_revision)?;
                (repo.find_commit(base)?.tree()?, to.tree()?)
            } else {
                (
                    from.peel_to_tree().map_err(invalid_revision)?,
                    to.peel_to_tree().map_err(invalid_revision)?,
                )
            };
            let diff = repo.diff_tree_to_tree(Some(&from_tree), Some(&to_tree), None)?;
            collect_diff_paths(&diff, &mut changed);
        } else {
            let base_obj =
                repo.revparse_single(spec)
                    .map_err(|e| RepoDiffError::InvalidRevision {
                        rev: spec.to_owned(),
                        detail: e.message().to_owned(),
                    })?;
            let base_tree =
                base_obj
                    .peel_to_tree()
                    .map_err(|e| RepoDiffError::InvalidRevision {
                        rev: spec.to_owned(),
                        detail: e.message().to_owned(),
                    })?;
            if repo.is_bare() {
                let head_tree = repo.head().ok().and_then(|h| h.peel_to_tree().ok());
                let diff = repo.diff_tree_to_tree(Some(&base_tree), head_tree.as_ref(), None)?;
                collect_diff_paths(&diff, &mut changed);
            } else {
                let diff = repo.diff_tree_to_workdir_with_index(
                    Some(&base_tree),
                    Some(&mut read_only_diff()),
                )?;
                collect_diff_paths(&diff, &mut changed);
            }
        }
        return Ok(changed.into_iter().collect());
    }

    let head_commit = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
    let head_tree = head_commit.as_ref().and_then(|c| c.tree().ok());

    if !repo.is_bare() {
        let diff =
            repo.diff_tree_to_workdir_with_index(head_tree.as_ref(), Some(&mut read_only_diff()))?;
        collect_diff_paths(&diff, &mut changed);
    }

    if changed.is_empty()
        && let Some(commit) = &head_commit
        && commit.parent_count() > 0
    {
        let parent_tree = commit.parent(0)?.tree()?;
        let diff = repo.diff_tree_to_tree(Some(&parent_tree), head_tree.as_ref(), None)?;
        collect_diff_paths(&diff, &mut changed);
    }

    Ok(changed.into_iter().collect())
}
