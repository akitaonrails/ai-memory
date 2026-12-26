//! Repository/worktree identity and non-mutating boundary checkpoints.

use std::path::{Path, PathBuf};
use std::process::Command;

use ai_memory_core::{WorkstreamCheckpoint, lower_hex};
use anyhow::{Context as _, Result};
use sha2::{Digest as _, Sha256};

/// Stable identity used to select a workstream without relying only on CWD.
#[derive(Debug, Clone)]
pub struct RepositoryIdentity {
    /// Canonical host cwd.
    pub cwd: PathBuf,
    /// Repository identity hash shared by linked worktrees.
    pub repo_fingerprint: String,
    /// Worktree-specific identity hash.
    pub worktree_fingerprint: String,
    /// Legacy remote-seeded fingerprints (`git-remotes\n{origin}`), present
    /// when `origin` exists and yields fingerprints different from canonical.
    /// Callers pass these alongside canonical fingerprints so existing
    /// workstreams created before remote decoupling migrate transparently.
    pub legacy_fingerprints: Option<RepositoryFingerprints>,
    /// Current non-mutating Git checkpoint.
    pub checkpoint: WorkstreamCheckpoint,
    /// The URL `git push` to `origin` uses (`pushurl`, or `url` after any
    /// `pushInsteadOf`). The ai-jail `ssh` default reads it.
    pub origin_push_url: Option<String>,
    /// Whether the cwd is a linked worktree (its git dir differs from the
    /// repository's common dir), whose metadata ai-jail must mount writable
    /// for the agent to commit.
    pub linked_worktree: bool,
}

/// Stable checkout keys, without scanning files or collecting a checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryFingerprints {
    /// Repository identity hash shared by linked worktrees.
    pub repo_fingerprint: String,
    /// Worktree-specific identity hash.
    pub worktree_fingerprint: String,
}

struct RepositoryMetadata {
    cwd: PathBuf,
    fingerprints: RepositoryFingerprints,
    legacy_fingerprints: Option<RepositoryFingerprints>,
    linked_worktree: bool,
}

/// Inspect the current checkout without committing, stashing, resetting, or
/// otherwise changing it.
pub fn inspect_repository(cwd: &Path) -> Result<RepositoryIdentity> {
    let metadata = inspect_metadata(cwd)?;
    Ok(RepositoryIdentity {
        checkpoint: checkpoint(&metadata.cwd),
        origin_push_url: git(&metadata.cwd, &["remote", "get-url", "--push", "origin"])
            .as_deref()
            .and_then(|urls| urls.lines().next())
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned),
        cwd: metadata.cwd,
        repo_fingerprint: metadata.fingerprints.repo_fingerprint,
        worktree_fingerprint: metadata.fingerprints.worktree_fingerprint,
        legacy_fingerprints: metadata.legacy_fingerprints,
        linked_worktree: metadata.linked_worktree,
    })
}

/// Inspect only the stable keys needed to list checkout-local workstreams.
///
/// Listing must not run `git status`: a large working tree or an unavailable
/// filesystem-monitor hook can otherwise block the picker before its first frame.
pub fn inspect_repository_fingerprints(cwd: &Path) -> Result<RepositoryFingerprints> {
    Ok(inspect_metadata(cwd)?.fingerprints)
}

/// Inspect canonical and optional legacy (remote-seeded) checkout fingerprints
/// without running `git status`.
pub fn inspect_repository_fingerprints_with_legacy(
    cwd: &Path,
) -> Result<(RepositoryFingerprints, Option<RepositoryFingerprints>)> {
    let metadata = inspect_metadata(cwd)?;
    Ok((metadata.fingerprints, metadata.legacy_fingerprints))
}

fn inspect_metadata(cwd: &Path) -> Result<RepositoryMetadata> {
    let canonical = cwd
        .canonicalize()
        .with_context(|| format!("canonicalizing managed run cwd {}", cwd.display()))?;
    let git_root = git(&canonical, &["rev-parse", "--show-toplevel"]);
    let common_dir = git(
        &canonical,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    let git_dir = git(
        &canonical,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    );
    let remotes = git(&canonical, &["remote", "get-url", "--all", "origin"]);

    // Seed canonical fingerprints from local git metadata only (never `origin`
    // URLs), so adding, changing, or removing `origin` cannot orphan checkout
    // workstreams (#2423). `--git-common-dir` is still shared across linked
    // worktrees while `--git-dir` distinguishes each worktree.
    let repo_seed = match (&git_root, &common_dir) {
        (_, Some(common)) => format!("git-common\n{common}"),
        (Some(root), _) => format!("git-root\n{root}"),
        _ => format!("directory\n{}", canonical.display()),
    };
    let fingerprints = fingerprints_for_repo_seed(
        &repo_seed,
        git_dir.as_deref(),
        git_root.as_deref(),
        &canonical,
    );
    let legacy_fingerprints = remotes
        .as_deref()
        .filter(|remotes| !remotes.trim().is_empty())
        .map(|remotes| {
            let legacy_seed = format!("git-remotes\n{remotes}");
            fingerprints_for_repo_seed(
                &legacy_seed,
                git_dir.as_deref(),
                git_root.as_deref(),
                &canonical,
            )
        })
        .filter(|legacy| legacy != &fingerprints);
    Ok(RepositoryMetadata {
        cwd: canonical,
        fingerprints,
        legacy_fingerprints,
        linked_worktree: matches!(
            (&git_dir, &common_dir),
            (Some(git_dir), Some(common)) if git_dir != common
        ),
    })
}

fn fingerprints_for_repo_seed(
    repo_seed: &str,
    git_dir: Option<&str>,
    git_root: Option<&str>,
    canonical: &Path,
) -> RepositoryFingerprints {
    let repo_fingerprint = sha256(repo_seed);
    let worktree_seed = match (git_dir, git_root) {
        (Some(git_dir), _) => format!("{repo_fingerprint}\ngit-dir\n{git_dir}"),
        (_, Some(root)) => format!("{repo_fingerprint}\nroot\n{root}"),
        _ => format!("{repo_fingerprint}\ncwd\n{}", canonical.display()),
    };
    RepositoryFingerprints {
        repo_fingerprint,
        worktree_fingerprint: sha256(&worktree_seed),
    }
}

fn checkpoint(cwd: &Path) -> WorkstreamCheckpoint {
    let status = status_bytes(cwd);
    let changed_paths = status
        .as_deref()
        .map(parse_status_paths)
        .unwrap_or_default();
    WorkstreamCheckpoint {
        head: git(cwd, &["rev-parse", "HEAD"]),
        branch: git(cwd, &["branch", "--show-current"]).map(|branch| {
            if branch.is_empty() {
                "(detached HEAD)".to_string()
            } else {
                branch
            }
        }),
        dirty_hash: status
            .as_deref()
            .and_then(|bytes| (!bytes.is_empty()).then(|| lower_hex(Sha256::digest(bytes)))),
        changed_paths,
    }
}

/// The git worktree root above `cwd`, or `None` outside a worktree.
pub(crate) fn worktree_root(cwd: &Path) -> Option<PathBuf> {
    git(cwd, &["rev-parse", "--show-toplevel"])
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = git_bytes(cwd, args)?;
    String::from_utf8(output)
        .ok()
        .map(|value| value.trim().to_string())
}

/// The checkout's changes in `git status --porcelain=v1 -z` form, read with
/// libgit2.
///
/// The checkout belongs to whoever writes its `.git` directory, which under
/// `ai-memory run` includes the confined agent, and this runs on the host
/// outside the jail. `git status` would run programs that the repository's
/// own config names: the `core.fsmonitor` command, and the clean filter of
/// any `filter.<name>` driver an attributes file selects. A `-c` override
/// can switch off the first but not a filter driver git has no list of, so
/// the status comes from libgit2, which starts no process: it supports
/// neither a filesystem monitor nor external filter drivers.
///
/// Untracked files are left out under `status.showUntrackedFiles=no` or any
/// boolean false spelling of it, as `git status` does: git reads a boolean
/// value first, false as `no` and true as `normal`
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-statusshowUntrackedFiles>). A repository libgit2 opens but cannot read the status
/// of is logged, since the empty checkpoint would otherwise read as clean.
fn status_bytes(cwd: &Path) -> Option<Vec<u8>> {
    let repo = git2::Repository::discover(cwd).ok()?;
    let hide_untracked = repo
        .config()
        .and_then(|config| config.get_string("status.showUntrackedFiles"))
        .is_ok_and(|value| value == "no" || git2::Config::parse_bool(value).is_ok_and(|on| !on));
    let mut options = git2::StatusOptions::new();
    options
        .include_untracked(!hide_untracked)
        .recurse_untracked_dirs(false)
        .include_ignored(false)
        .renames_head_to_index(true);
    let statuses = repo
        .statuses(Some(&mut options))
        .inspect_err(|error| {
            tracing::warn!(
                cwd = %cwd.display(),
                %error,
                "cannot read git status; the checkpoint records no changes"
            );
        })
        .ok()?;
    let mut out = Vec::new();
    for entry in statuses.iter() {
        let status = entry.status();
        let (index, worktree) = status_codes(status);
        let renamed = entry
            .head_to_index()
            .filter(|_| status.contains(git2::Status::INDEX_RENAMED));
        let path = renamed
            .as_ref()
            .and_then(|delta| delta.new_file().path_bytes())
            .unwrap_or_else(|| entry.path_bytes());
        out.extend_from_slice(&[index, worktree, b' ']);
        out.extend_from_slice(path);
        out.push(0);
        if let Some(old_path) = renamed.and_then(|delta| delta.old_file().path_bytes()) {
            out.extend_from_slice(old_path);
            out.push(0);
        }
    }
    Some(out)
}

/// The porcelain v1 `XY` pair for one libgit2 status entry.
fn status_codes(status: git2::Status) -> (u8, u8) {
    use git2::Status as S;
    if status.contains(S::CONFLICTED) {
        return (b'U', b'U');
    }
    if status.contains(S::WT_NEW) && !status.intersects(S::INDEX_NEW | S::INDEX_RENAMED) {
        return (b'?', b'?');
    }
    let index = if status.contains(S::INDEX_NEW) {
        b'A'
    } else if status.contains(S::INDEX_RENAMED) {
        b'R'
    } else if status.contains(S::INDEX_DELETED) {
        b'D'
    } else if status.contains(S::INDEX_TYPECHANGE) {
        b'T'
    } else if status.contains(S::INDEX_MODIFIED) {
        b'M'
    } else {
        b' '
    };
    let worktree = if status.contains(S::WT_DELETED) {
        b'D'
    } else if status.contains(S::WT_TYPECHANGE) {
        b'T'
    } else if status.intersects(S::WT_MODIFIED | S::WT_RENAMED) {
        b'M'
    } else {
        b' '
    };
    (index, worktree)
}

fn git_bytes(cwd: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut command = Command::new("git");
    hide_console(&mut command);
    // None of the commands run here reads the index or creates a commit, so
    // the checkout's config names no program for them today. Pin the two
    // settings that would anyway, so a later command added here cannot run
    // a `core.fsmonitor` command or a hook from a checkout the agent wrote.
    let output = command
        .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath="])
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt as _;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

fn parse_status_paths(status: &[u8]) -> Vec<String> {
    let mut entries = status.split(|byte| *byte == 0).peekable();
    let mut paths = Vec::new();
    while let Some(entry) = entries.next() {
        if entry.len() <= 3 {
            continue;
        }
        if let Ok(path) = String::from_utf8(entry[3..].to_vec()) {
            paths.push(path);
        }
        if entry[..2]
            .iter()
            .any(|status| matches!(*status, b'R' | b'C'))
            && let Some(old_path) = entries.next()
            && let Ok(path) = String::from_utf8(old_path.to_vec())
        {
            paths.push(path);
        }
        if paths.len() >= 256 {
            break;
        }
    }
    paths.truncate(256);
    paths
}

fn sha256(value: &str) -> String {
    lower_hex(Sha256::digest(value.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Persisted fingerprints (dirty hashes, path digests) are lowercase
    /// SHA-256 hex; pin the encoding against a known vector.
    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn non_git_directory_has_stable_distinct_fingerprints() {
        let temp = tempfile::tempdir().unwrap();
        let first = inspect_repository(temp.path()).unwrap();
        let second = inspect_repository(temp.path()).unwrap();
        assert_eq!(first.repo_fingerprint, second.repo_fingerprint);
        assert_eq!(first.worktree_fingerprint, second.worktree_fingerprint);
        assert_eq!(first.repo_fingerprint.len(), 64);
        assert_eq!(first.origin_push_url, None);
        assert!(!first.linked_worktree);
        let lightweight = inspect_repository_fingerprints(temp.path()).unwrap();
        assert_eq!(lightweight.repo_fingerprint, first.repo_fingerprint);
        assert_eq!(lightweight.worktree_fingerprint, first.worktree_fingerprint);
    }

    fn git_fixture(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    /// The ai-jail toggle defaults key off these two facts: an SSH-style
    /// `origin` pre-checks `ssh`, and only a linked worktree shows `worktree`.
    #[test]
    fn reports_origin_push_url_and_linked_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        std::fs::create_dir(&main).unwrap();
        git_fixture(&main, &["init", "-q"]);
        git_fixture(
            &main,
            &["remote", "add", "origin", "git@github.com:example/repo.git"],
        );
        git_fixture(
            &main,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-gpg-sign",
                "-m",
                "init",
            ],
        );
        let primary = inspect_repository(&main).unwrap();
        assert_eq!(
            primary.origin_push_url.as_deref(),
            Some("git@github.com:example/repo.git")
        );
        assert!(!primary.linked_worktree, "the main checkout is not linked");

        let linked = temp.path().join("linked");
        git_fixture(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked.to_str().unwrap(),
            ],
        );
        let worktree = inspect_repository(&linked).unwrap();
        assert!(worktree.linked_worktree);
        assert_eq!(worktree.origin_push_url, primary.origin_push_url);
        for (path, full) in [(&main, &primary), (&linked, &worktree)] {
            let lightweight = inspect_repository_fingerprints(path).unwrap();
            assert_eq!(lightweight.repo_fingerprint, full.repo_fingerprint);
            assert_eq!(lightweight.worktree_fingerprint, full.worktree_fingerprint);
        }
        assert_eq!(primary.repo_fingerprint, worktree.repo_fingerprint);
        assert_ne!(primary.worktree_fingerprint, worktree.worktree_fingerprint);
    }

    /// The push URL counts, not the fetch URL. The `.invalid` host keeps a
    /// contributor's global `pushInsteadOf` out of the first case.
    #[test]
    fn origin_push_url_follows_push_rewrites() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git_fixture(repo, &["init", "-q"]);
        git_fixture(
            repo,
            &[
                "remote",
                "add",
                "origin",
                "https://git.example.invalid/example/repo.git",
            ],
        );
        assert_eq!(
            inspect_repository(repo).unwrap().origin_push_url.as_deref(),
            Some("https://git.example.invalid/example/repo.git")
        );

        git_fixture(
            repo,
            &[
                "config",
                "url.git@git.example.invalid:.pushInsteadOf",
                "https://git.example.invalid/",
            ],
        );
        assert_eq!(
            inspect_repository(repo).unwrap().origin_push_url.as_deref(),
            Some("git@git.example.invalid:example/repo.git")
        );

        git_fixture(
            repo,
            &[
                "config",
                "remote.origin.pushurl",
                "work-gh:example/repo.git",
            ],
        );
        assert_eq!(
            inspect_repository(repo).unwrap().origin_push_url.as_deref(),
            Some("work-gh:example/repo.git")
        );
    }

    #[test]
    fn checkpoint_honours_hidden_untracked_files() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git_fixture(repo, &["init", "-q"]);
        std::fs::write(repo.join("tracked.txt"), "one\n").unwrap();
        git_fixture(repo, &["add", "tracked.txt"]);
        git_fixture(repo, &["commit", "-q", "--no-gpg-sign", "-m", "init"]);
        git_fixture(repo, &["config", "status.showUntrackedFiles", "no"]);
        std::fs::write(repo.join("untracked.txt"), "new\n").unwrap();
        assert!(checkpoint(repo).changed_paths.is_empty());

        std::fs::write(repo.join("tracked.txt"), "two\n").unwrap();
        assert_eq!(checkpoint(repo).changed_paths, ["tracked.txt"]);
    }

    /// Git reads a boolean first: a false spelling hides untracked files
    /// like `no`, a true one shows them like `normal`.
    #[test]
    fn checkpoint_reads_boolean_show_untracked_files_like_git() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git_fixture(repo, &["init", "-q"]);
        std::fs::write(repo.join("tracked.txt"), "one\n").unwrap();
        git_fixture(repo, &["add", "tracked.txt"]);
        git_fixture(repo, &["commit", "-q", "--no-gpg-sign", "-m", "init"]);
        std::fs::write(repo.join("untracked.txt"), "new\n").unwrap();
        for hidden in ["false", "off", "0", "FALSE"] {
            git_fixture(repo, &["config", "status.showUntrackedFiles", hidden]);
            assert!(checkpoint(repo).changed_paths.is_empty(), "{hidden}");
        }
        for shown in ["true", "yes", "1", "normal", "all"] {
            git_fixture(repo, &["config", "status.showUntrackedFiles", shown]);
            assert_eq!(checkpoint(repo).changed_paths, ["untracked.txt"], "{shown}");
        }
    }

    #[test]
    fn status_parser_handles_spaces_without_shell_splitting() {
        let paths = parse_status_paths(b" M path with spaces.rs\0?? new.txt\0");
        assert_eq!(paths, ["path with spaces.rs", "new.txt"]);
    }

    #[test]
    fn status_parser_preserves_both_rename_paths() {
        let paths = parse_status_paths(b"R  new name.rs\0old name.rs\0");
        assert_eq!(paths, ["new name.rs", "old name.rs"]);
    }

    #[test]
    fn origin_remote_changes_do_not_change_canonical_fingerprints() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        std::fs::create_dir(&main).unwrap();
        git_fixture(&main, &["init", "-q"]);
        git_fixture(
            &main,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-gpg-sign",
                "-m",
                "init",
            ],
        );

        let before = inspect_repository(&main).unwrap();
        assert!(before.legacy_fingerprints.is_none());

        // Adding origin must not change canonical fingerprints, and exposes legacy alias.
        git_fixture(
            &main,
            &[
                "remote",
                "add",
                "origin",
                "https://git.example.invalid/example/repo.git",
            ],
        );
        let with_https = inspect_repository(&main).unwrap();
        assert_eq!(with_https.repo_fingerprint, before.repo_fingerprint);
        assert_eq!(with_https.worktree_fingerprint, before.worktree_fingerprint);
        let legacy_https = with_https
            .legacy_fingerprints
            .clone()
            .expect("origin should expose legacy remote-seeded fingerprints");
        assert_ne!(legacy_https.repo_fingerprint, before.repo_fingerprint);
        assert_ne!(
            legacy_https.worktree_fingerprint,
            before.worktree_fingerprint
        );
        let (light_canonical, light_legacy) =
            inspect_repository_fingerprints_with_legacy(&main).unwrap();
        assert_eq!(light_canonical.repo_fingerprint, before.repo_fingerprint);
        assert_eq!(
            light_canonical.worktree_fingerprint,
            before.worktree_fingerprint
        );
        assert_eq!(light_legacy, Some(legacy_https.clone()));

        // Changing origin https -> ssh must not change canonical fingerprints.
        git_fixture(
            &main,
            &[
                "remote",
                "set-url",
                "origin",
                "git@git.example.invalid:example/repo.git",
            ],
        );
        let with_ssh = inspect_repository(&main).unwrap();
        assert_eq!(with_ssh.repo_fingerprint, before.repo_fingerprint);
        assert_eq!(with_ssh.worktree_fingerprint, before.worktree_fingerprint);
        assert_eq!(
            with_ssh.origin_push_url.as_deref(),
            Some("git@git.example.invalid:example/repo.git")
        );
        assert_ne!(with_ssh.legacy_fingerprints, Some(legacy_https));

        // Linked worktree still shares canonical repo_fingerprint and differs on worktree_fingerprint.
        let linked = temp.path().join("linked");
        git_fixture(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked.to_str().unwrap(),
            ],
        );
        let linked_id = inspect_repository(&linked).unwrap();
        assert!(linked_id.linked_worktree);
        assert_eq!(linked_id.repo_fingerprint, before.repo_fingerprint);
        assert_ne!(linked_id.worktree_fingerprint, before.worktree_fingerprint);

        // Removing origin must not change canonical fingerprints and clears legacy alias.
        git_fixture(&main, &["remote", "remove", "origin"]);
        let without_origin = inspect_repository(&main).unwrap();
        assert_eq!(without_origin.repo_fingerprint, before.repo_fingerprint);
        assert_eq!(
            without_origin.worktree_fingerprint,
            before.worktree_fingerprint
        );
        assert!(without_origin.legacy_fingerprints.is_none());
        let linked_without_origin = inspect_repository(&linked).unwrap();
        assert_eq!(
            linked_without_origin.repo_fingerprint,
            before.repo_fingerprint
        );
        assert_eq!(
            linked_without_origin.worktree_fingerprint,
            linked_id.worktree_fingerprint
        );
    }

    /// The checkpoint runs on the host while the agent can write `.git`, so a
    /// program the checkout's config names must not run. The control `git
    /// status` at the end proves the fixture really arms both programs.
    #[cfg(unix)]
    #[test]
    fn checkpoint_runs_no_program_the_checkout_config_names() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git_fixture(&repo, &["init", "-q"]);
        std::fs::write(repo.join("tracked.txt"), "one\n").unwrap();
        git_fixture(&repo, &["add", "tracked.txt"]);
        git_fixture(&repo, &["commit", "-q", "--no-gpg-sign", "-m", "init"]);

        let canary = temp.path().join("ran");
        let program = temp.path().join("probe.sh");
        std::fs::write(
            &program,
            format!("#!/bin/sh\necho \"$0\" >> '{}'\ncat\n", canary.display()),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let program = program.display().to_string();
        git_fixture(&repo, &["config", "core.fsmonitor", &program]);
        git_fixture(&repo, &["config", "filter.probe.clean", &program]);
        std::fs::write(repo.join(".git/info/attributes"), "*.txt filter=probe\n").unwrap();
        std::fs::write(repo.join("tracked.txt"), "one\ntwo\n").unwrap();

        let identity = inspect_repository(&repo).unwrap();
        assert_eq!(identity.checkpoint.changed_paths, ["tracked.txt"]);
        assert!(identity.checkpoint.dirty_hash.is_some());
        assert!(
            !canary.exists(),
            "the checkpoint ran a program from the checkout's config"
        );

        let status = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["status", "--porcelain=v1", "-z"])
            .output()
            .unwrap();
        assert!(status.status.success());
        assert!(canary.exists(), "the fixture no longer arms git status");
    }

    /// libgit2 replaced `git status --porcelain=v1 -z`; the paths a checkpoint
    /// records must stay the ones git reports, renames included.
    #[test]
    fn checkpoint_paths_match_git_status() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git_fixture(repo, &["init", "-q"]);
        for name in ["kept.txt", "moved.txt", "gone.txt", "staged.txt"] {
            std::fs::write(
                repo.join(name),
                format!("{name} body that is long enough\n"),
            )
            .unwrap();
        }
        git_fixture(repo, &["add", "."]);
        git_fixture(repo, &["commit", "-q", "--no-gpg-sign", "-m", "init"]);
        git_fixture(repo, &["mv", "moved.txt", "renamed file.txt"]);
        std::fs::remove_file(repo.join("gone.txt")).unwrap();
        std::fs::write(repo.join("kept.txt"), "changed\n").unwrap();
        std::fs::write(repo.join("staged.txt"), "staged change\n").unwrap();
        git_fixture(repo, &["add", "staged.txt"]);
        std::fs::create_dir(repo.join("new dir")).unwrap();
        std::fs::write(repo.join("new dir/a.txt"), "a\n").unwrap();
        std::fs::write(repo.join("untracked.txt"), "u\n").unwrap();

        let git_status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["status", "--porcelain=v1", "-z"])
            .output()
            .unwrap();
        assert!(git_status.status.success());
        let mut expected = parse_status_paths(&git_status.stdout);
        let mut actual = checkpoint(repo).changed_paths;
        expected.sort();
        actual.sort();
        assert_eq!(actual, expected);
        assert!(actual.contains(&"moved.txt".to_string()));
        assert!(actual.contains(&"new dir/".to_string()));
    }
}
