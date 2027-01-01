//! Zero-LLM `ungrounded` and `code_stale` findings in `run_lint`.

use std::fs;
use std::path::Path;

use ai_memory_consolidate::{
    CodeStaleDrift, CodeStaleStatus, LintOptions, changed_files_in_repo,
    inspect_source_files_in_repo, run_lint,
};
use ai_memory_core::{
    ActorContext, AgentKind, NewObservation, NewSession, ObservationKind, PageEvidence,
    PageEvidenceKind, PagePath, PageSource, ProjectId, Sanitized, Sanitizer, SessionId,
    SourceObservations, Tier, WorkspaceId,
};
use ai_memory_store::{PageWithSourceFiles, Store};
use ai_memory_wiki::{Wiki, WritePageRequest};
use rusqlite::{Connection, params};
use tempfile::TempDir;

struct Fixture {
    tmp: TempDir,
    store: Store,
    wiki: Wiki,
    ws: WorkspaceId,
    proj: ProjectId,
}

async fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default".to_owned())
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "app".to_owned(), None)
        .await
        .unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    Fixture {
        tmp,
        store,
        wiki,
        ws,
        proj,
    }
}

fn commit_files(repo: &git2::Repository, files: &[(&str, &str)], message: &str) -> String {
    let workdir = repo.workdir().unwrap();
    let mut index = repo.index().unwrap();
    for (rel, content) in files {
        let full = workdir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&full, content).unwrap();
        index.add_path(Path::new(rel)).unwrap();
    }
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let parents: Vec<git2::Commit<'_>> = repo
        .head()
        .ok()
        .and_then(|h| h.peel_to_commit().ok())
        .into_iter()
        .collect();
    let parent_refs: Vec<&git2::Commit<'_>> = parents.iter().collect();
    repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parent_refs)
        .unwrap()
        .to_string()
}

#[test]
fn source_inspection_never_rewrites_the_checkout_index() {
    let dir = TempDir::new().unwrap();
    let repo = git2::Repository::init(dir.path()).unwrap();
    let commit = commit_files(&repo, &[("src/lib.rs", "pub fn a() {}\n")], "Add lib");
    commit_files(&repo, &[("src/other.rs", "pub fn b() {}\n")], "Add other");
    // Same bytes, newer mtime: a stat-dirty entry libgit2 2.0 would refresh.
    let file = fs::File::options()
        .write(true)
        .open(dir.path().join("src/lib.rs"))
        .unwrap();
    file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(120))
        .unwrap();
    drop(file);
    let index_path = dir.path().join(".git/index");
    let before = fs::read(&index_path).unwrap();
    let pages = [PageWithSourceFiles {
        path: "decisions/lib.md".into(),
        title: "Lib".into(),
        tier: Tier::Semantic,
        kind: None,
        source_files: vec![PageSource {
            path: "src/lib.rs".into(),
            commit,
        }],
    }];

    assert!(inspect_source_files_in_repo(dir.path(), &pages).is_empty());
    assert!(changed_files_in_repo(dir.path(), None).unwrap().len() <= 1);
    assert!(changed_files_in_repo(dir.path(), Some("HEAD~1")).is_ok());

    assert_eq!(fs::read(&index_path).unwrap(), before);
}

#[test]
fn code_stale_reports_staged_and_unstaged_deletions_but_skips_sparse_paths() {
    let dir = TempDir::new().unwrap();
    let repo = git2::Repository::init(dir.path()).unwrap();
    let files = [
        ("clean.txt", "clean\n"),
        ("sparse.txt", "sparse\n"),
        ("staged.txt", "staged\n"),
        ("unstaged.txt", "unstaged\n"),
        ("nested/ancestor_file.txt", "ancestor\n"),
        ("replaced_by_dir.txt", "was-file\n"),
    ];
    let commit = commit_files(&repo, &files, "Add sources");
    let pages = [PageWithSourceFiles {
        path: "decisions/sources.md".into(),
        title: "Source references".into(),
        tier: Tier::Semantic,
        kind: None,
        source_files: files
            .into_iter()
            .map(|(path, _)| PageSource {
                path: path.into(),
                commit: commit.clone(),
            })
            .collect(),
    }];
    assert!(inspect_source_files_in_repo(dir.path(), &pages).is_empty());

    // Mirror the index and worktree states after git rm, rm, sparse checkout,
    // ancestor-directory-replaced-by-file, and file-replaced-by-directory.
    let mut index = repo.index().unwrap();
    index.remove_path(Path::new("staged.txt")).unwrap();
    index
        .remove_path(Path::new("nested/ancestor_file.txt"))
        .unwrap();
    index.remove_path(Path::new("replaced_by_dir.txt")).unwrap();
    let mut sparse = index.get_path(Path::new("sparse.txt"), 0).unwrap();
    sparse.flags_extended |= 1 << 14; // GIT_IDXENTRY_SKIP_WORKTREE
    index.add(&sparse).unwrap();
    index.write().unwrap();
    for path in ["staged.txt", "unstaged.txt", "sparse.txt"] {
        fs::remove_file(dir.path().join(path)).unwrap();
    }
    fs::remove_dir_all(dir.path().join("nested")).unwrap();
    fs::write(dir.path().join("nested"), "regular file at ancestor\n").unwrap();
    fs::remove_file(dir.path().join("replaced_by_dir.txt")).unwrap();
    fs::create_dir(dir.path().join("replaced_by_dir.txt")).unwrap();

    let drifts = inspect_source_files_in_repo(dir.path(), &pages);
    let actual: Vec<_> = drifts
        .iter()
        .map(|drift| (drift.source_file.as_str(), drift.status))
        .collect();
    assert_eq!(
        actual,
        [
            ("nested/ancestor_file.txt", CodeStaleStatus::Missing),
            ("replaced_by_dir.txt", CodeStaleStatus::Missing),
            ("staged.txt", CodeStaleStatus::Missing),
            ("unstaged.txt", CodeStaleStatus::Missing),
        ]
    );
}

#[tokio::test]
async fn ungrounded_lint_flags_pruned_compiled_page_and_skips_manual_and_session_pages() {
    let fx = fixture().await;

    let sid = SessionId::new();
    fx.store
        .writer
        .begin_session(NewSession {
            occurred_at: None,
            id: sid,
            workspace_id: fx.ws,
            project_id: fx.proj,
            agent_kind: AgentKind::ClaudeCode,
            cwd: None,
            actor_user: None,
            origin: None,
            lineage: None,
        })
        .await
        .unwrap();
    let obs = fx
        .store
        .writer
        .insert_observation(Sanitized::new(
            NewObservation {
                occurred_at: Some(1_000),
                session_id: sid,
                workspace_id: fx.ws,
                project_id: fx.proj,
                kind: ObservationKind::UserPrompt,
                extension: None,
                source_event: None,
                title: "prompt".into(),
                body: "always validate webhook signatures".into(),
                importance: 5,
                file_path: None,
                trust_class: None,
            },
            &Sanitizer::builtin(),
        ))
        .await
        .unwrap();

    let cite = vec![PageEvidence {
        kind: PageEvidenceKind::Session,
        source_id: sid.to_string(),
        observations: SourceObservations::Listed(vec![obs]),
    }];

    // Compiled knowledge page citing `obs`.
    fx.wiki
        .write_page(WritePageRequest {
            workspace_id: fx.ws,
            project_id: fx.proj,
            path: PagePath::new("decisions/webhooks.md").unwrap(),
            frontmatter: serde_json::json!({ "kind": "decision" }),
            body: "# Webhook validation\n\nVerify HMAC before parsing.".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Webhook validation".into()),
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: cite.clone(),
            trust_class: None,
        })
        .await
        .unwrap();

    // Session summary citing `obs` -> must NOT be flagged as ungrounded.
    fx.wiki
        .write_page(WritePageRequest {
            workspace_id: fx.ws,
            project_id: fx.proj,
            path: PagePath::new(format!("sessions/{sid}.md")).unwrap(),
            frontmatter: serde_json::json!({ "session_id": sid.to_string() }),
            body: "# Session summary\n\nValidated webhooks.".into(),
            tier: Tier::Episodic,
            pinned: false,
            title: Some("Session summary".into()),
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: cite,
            trust_class: None,
        })
        .await
        .unwrap();

    // Pre-V112 / manual page (no `page_sources` rows) -> must NOT be flagged.
    fx.wiki
        .write_page(WritePageRequest {
            workspace_id: fx.ws,
            project_id: fx.proj,
            path: PagePath::new("notes/manual.md").unwrap(),
            frontmatter: serde_json::json!({}),
            body: "# Manual note\n\nWritten directly.".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Manual note".into()),
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    let opts = LintOptions {
        dry_run: true,
        use_llm: false,
        ..LintOptions::default()
    };

    let before = run_lint(
        &fx.store.reader,
        &fx.wiki,
        None,
        fx.ws,
        fx.proj,
        opts.clone(),
    )
    .await
    .unwrap();
    assert!(
        !before.findings.iter().any(|f| f.kind == "ungrounded"),
        "grounded page must not be flagged before prune: {:?}",
        before.findings
    );

    // Prune the observation row while keeping the compiled page.
    {
        let conn = Connection::open(fx.tmp.path().join("db/memory.sqlite")).unwrap();
        conn.execute(
            "DELETE FROM observations WHERE id = ?1",
            params![obs.as_bytes()],
        )
        .unwrap();
    }

    let after = run_lint(
        &fx.store.reader,
        &fx.wiki,
        None,
        fx.ws,
        fx.proj,
        opts.clone(),
    )
    .await
    .unwrap();
    let ungrounded: Vec<_> = after
        .findings
        .iter()
        .filter(|f| f.kind == "ungrounded")
        .collect();
    assert_eq!(ungrounded.len(), 1, "findings: {:?}", after.findings);
    assert_eq!(ungrounded[0].severity, "info");
    assert_eq!(ungrounded[0].pages, vec!["decisions/webhooks.md"]);

    // Rewriting the page manually (new version without `page_sources`) clears `ungrounded`.
    fx.wiki
        .write_page(WritePageRequest {
            workspace_id: fx.ws,
            project_id: fx.proj,
            path: PagePath::new("decisions/webhooks.md").unwrap(),
            frontmatter: serde_json::json!({ "kind": "decision" }),
            body: "# Webhook validation\n\nRe-verified by operator.".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("Webhook validation".into()),
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    let rechecked = run_lint(&fx.store.reader, &fx.wiki, None, fx.ws, fx.proj, opts)
        .await
        .unwrap();
    assert!(
        !rechecked.findings.iter().any(|f| f.kind == "ungrounded"),
        "superseding manual rewrite must clear ungrounded: {:?}",
        rechecked.findings
    );
}

#[tokio::test]
async fn code_stale_lint_detects_modified_and_missing_files_and_skips_clean_and_unknown_commits() {
    let fx = fixture().await;
    let repo_dir = TempDir::new().unwrap();
    let repo = git2::Repository::init(repo_dir.path()).unwrap();

    let c1 = commit_files(
        &repo,
        &[
            ("src/clean.rs", "pub fn clean() -> u32 { 1 }\n"),
            ("src/modified.rs", "pub fn retries() -> u32 { 3 }\n"),
            ("src/removed.rs", "pub fn legacy() {}\n"),
        ],
        "initial",
    );

    for (path, title, source_path, commit) in [
        (
            "decisions/clean.md",
            "Clean file",
            "src/clean.rs",
            c1.as_str(),
        ),
        (
            "decisions/modified.md",
            "Modified file",
            "src/modified.rs",
            &c1[..12],
        ),
        (
            "gotchas/missing.md",
            "Removed file",
            "src/removed.rs",
            c1.as_str(),
        ),
        (
            "notes/shallow.md",
            "Shallow commit",
            "src/clean.rs",
            "deadbeefcafe1234",
        ),
        (
            "notes/shallow-absent.md",
            "File from an unfetched branch",
            "src/other-branch.rs",
            "deadbeefcafe1234",
        ),
    ] {
        fx.wiki
            .write_page(WritePageRequest {
                workspace_id: fx.ws,
                project_id: fx.proj,
                path: PagePath::new(path).unwrap(),
                frontmatter: serde_json::json!({
                    "source_files": [{ "path": source_path, "commit": commit }]
                }),
                body: format!("# {title}\n\nBody."),
                tier: Tier::Semantic,
                pinned: false,
                title: Some(title.into()),
                admission_ctx: None,
                author_id: None,
                actor: ActorContext::anonymous(),
                evidence: Vec::new(),
                trust_class: None,
            })
            .await
            .unwrap();
    }

    // Before repo changes: zero `code_stale` findings (including the unknown shallow commit!).
    let baseline = run_lint(
        &fx.store.reader,
        &fx.wiki,
        None,
        fx.ws,
        fx.proj,
        LintOptions {
            dry_run: true,
            use_llm: false,
            repo_root: Some(repo_dir.path().to_path_buf()),
            ..LintOptions::default()
        },
    )
    .await
    .unwrap();
    assert!(
        !baseline.findings.iter().any(|f| f.kind == "code_stale"),
        "unchanged files and unknown shallow commit must be clean: {:?}",
        baseline.findings
    );

    // Modify `src/modified.rs` and remove `src/removed.rs` in a second commit.
    fs::remove_file(repo_dir.path().join("src/removed.rs")).unwrap();
    {
        let mut index = repo.index().unwrap();
        index.remove_path(Path::new("src/removed.rs")).unwrap();
        index.write().unwrap();
    }
    let _c2 = commit_files(
        &repo,
        &[("src/modified.rs", "pub fn retries() -> u32 { 5 }\n")],
        "update retries and drop legacy",
    );

    let report = run_lint(
        &fx.store.reader,
        &fx.wiki,
        None,
        fx.ws,
        fx.proj,
        LintOptions {
            dry_run: true,
            use_llm: false,
            repo_root: Some(repo_dir.path().to_path_buf()),
            // Also inject a fabricated client_code_stale entry to prove run_lint ignores it.
            client_code_stale: vec![CodeStaleDrift {
                page_path: "decisions/clean.md".into(),
                source_file: "src/not-recorded.rs".into(),
                recorded_commit: c1.clone(),
                status: CodeStaleStatus::Missing,
            }],
            ..LintOptions::default()
        },
    )
    .await
    .unwrap();

    let stale: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.kind == "code_stale")
        .collect();
    assert_eq!(stale.len(), 2, "findings: {:?}", report.findings);
    assert_eq!(stale[0].severity, "warning");
    assert_eq!(stale[0].pages, vec!["decisions/modified.md"]);
    assert!(
        stale[0].message.contains("modified"),
        "{}",
        stale[0].message
    );
    assert_eq!(stale[1].severity, "warning");
    assert_eq!(stale[1].pages, vec!["gotchas/missing.md"]);
    assert!(stale[1].message.contains("missing"), "{}", stale[1].message);
}

fn commit_blob_entries(
    repo: &git2::Repository,
    entries: &[(&str, &[u8])],
    message: &str,
) -> String {
    let workdir = repo.workdir().unwrap();
    let mut index = repo.index().unwrap();
    for (rel, bytes) in entries {
        let full = workdir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&full, bytes).unwrap();
        let oid = repo.blob(bytes).unwrap();
        let meta = fs::metadata(&full).unwrap();
        let entry = git2::IndexEntry {
            ctime: git2::IndexTime::new(0, 0),
            mtime: git2::IndexTime::new(0, 0),
            dev: 0,
            ino: 0,
            mode: 0o100644,
            uid: 0,
            gid: 0,
            file_size: u32::try_from(meta.len()).unwrap_or(0),
            id: oid,
            flags: 0,
            flags_extended: 0,
            path: (*rel).as_bytes().to_vec(),
        };
        index.add(&entry).unwrap();
    }
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let parents: Vec<git2::Commit<'_>> = repo
        .head()
        .ok()
        .and_then(|h| h.peel_to_commit().ok())
        .into_iter()
        .collect();
    let parent_refs: Vec<&git2::Commit<'_>> = parents.iter().collect();
    repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parent_refs)
        .unwrap()
        .to_string()
}

#[test]
fn code_stale_checks_present_sources_even_when_the_index_skips_them() {
    let dir = TempDir::new().unwrap();
    let repo = git2::Repository::init(dir.path()).unwrap();
    let commit = commit_blob_entries(
        &repo,
        &[
            (".gitattributes", b"*.txt text eol=crlf\n"),
            ("src/a.txt", b"base\n"),
        ],
        "record LF source",
    );
    let pages = [PageWithSourceFiles {
        path: "decisions/eol.md".into(),
        title: "EOL normalization".into(),
        tier: Tier::Semantic,
        kind: None,
        source_files: vec![PageSource {
            path: "src/a.txt".into(),
            commit,
        }],
    }];

    let path = Path::new("src/a.txt");
    let file = dir.path().join(path);
    let index_path = repo.path().join("index");
    let mut index = repo.index().unwrap();
    let check_copy = || {
        let before = fs::read(&index_path).unwrap();
        fs::write(&file, b"base\r\n").unwrap();
        assert!(inspect_source_files_in_repo(dir.path(), &pages).is_empty());

        fs::write(&file, b"edited\r\n").unwrap();
        let drifts = inspect_source_files_in_repo(dir.path(), &pages);
        assert_eq!(drifts.len(), 1);
        assert_eq!(drifts[0].status, CodeStaleStatus::Modified);
        assert_eq!(fs::read(&index_path).unwrap(), before);
    };

    let mut entry = index.get_path(path, 0).unwrap();
    entry.flags |= git2::IndexEntryFlag::VALID.bits();
    index.add(&entry).unwrap();
    index.write().unwrap();
    check_copy();

    entry.flags &= !git2::IndexEntryFlag::VALID.bits();
    entry.flags_extended |= git2::IndexEntryExtendedFlag::SKIP_WORKTREE.bits();
    index.add(&entry).unwrap();
    index.write().unwrap();
    check_copy();

    // A copy left behind by `git rm --cached` can also be ignored.
    index.remove_path(path).unwrap();
    index.write().unwrap();
    check_copy();
    fs::write(dir.path().join(".gitignore"), "src/a.txt\n").unwrap();
    check_copy();
}

#[tokio::test]
async fn code_stale_normalizes_crlf_working_tree_via_gitattributes_and_autocrlf() {
    // Part 1: `.gitattributes` `eol=crlf` + glob-character path + binary file + `run_lint`.
    let fx = fixture().await;
    let attr_dir = TempDir::new().unwrap();
    let attr_repo = git2::Repository::init(attr_dir.path()).unwrap();
    attr_repo
        .config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();

    let commit = commit_blob_entries(
        &attr_repo,
        &[
            (".gitattributes", b"*.txt text eol=crlf\n*.bin binary\n"),
            ("example.txt", b"line one\nline two\n"),
            ("docs/[slug].txt", b"slug line\n"),
            ("assets/logo.bin", b"\x89PNG\r\n\x1a\n\x00\x01\x02\x03"),
        ],
        "commit lf blobs with eol=crlf gitattributes",
    );

    let tracked_paths = ["example.txt", "docs/[slug].txt", "assets/logo.bin"];
    let pages = [PageWithSourceFiles {
        path: "decisions/eol.md".into(),
        title: "EOL normalization".into(),
        tier: Tier::Semantic,
        kind: None,
        source_files: tracked_paths
            .into_iter()
            .map(|path| PageSource {
                path: path.into(),
                commit: commit.clone(),
            })
            .collect(),
    }];

    fx.wiki
        .write_page(WritePageRequest {
            workspace_id: fx.ws,
            project_id: fx.proj,
            path: PagePath::new("decisions/eol.md").unwrap(),
            frontmatter: serde_json::json!({
                "source_files": [
                    { "path": "example.txt", "commit": commit },
                    { "path": "docs/[slug].txt", "commit": commit },
                    { "path": "assets/logo.bin", "commit": commit },
                ]
            }),
            body: "# EOL normalization\n\nBody.".into(),
            tier: Tier::Semantic,
            pinned: false,
            title: Some("EOL normalization".into()),
            admission_ctx: None,
            author_id: None,
            actor: ActorContext::anonymous(),
            evidence: Vec::new(),
            trust_class: None,
        })
        .await
        .unwrap();

    // Write CRLF directly on disk while index stat still holds LF byte sizes (stat-mismatch path).
    fs::write(
        attr_dir.path().join("example.txt"),
        b"line one\r\nline two\r\n",
    )
    .unwrap();
    fs::write(attr_dir.path().join("docs/[slug].txt"), b"slug line\r\n").unwrap();
    assert!(
        inspect_source_files_in_repo(attr_dir.path(), &pages).is_empty(),
        "CRLF working copy with unrefreshed LF index stat must normalize cleanly"
    );

    // Let libgit2 force-checkout HEAD and refresh index stat entries (normal git checkout path).
    attr_repo
        .checkout_head(Some(
            git2::build::CheckoutBuilder::new()
                .force()
                .update_index(true),
        ))
        .unwrap();
    assert_eq!(
        fs::read(attr_dir.path().join("example.txt")).unwrap(),
        b"line one\r\nline two\r\n"
    );
    assert!(
        inspect_source_files_in_repo(attr_dir.path(), &pages).is_empty(),
        "clean CRLF checkout must produce zero code_stale drifts"
    );

    let clean_report = run_lint(
        &fx.store.reader,
        &fx.wiki,
        None,
        fx.ws,
        fx.proj,
        LintOptions {
            dry_run: true,
            use_llm: false,
            repo_root: Some(attr_dir.path().to_path_buf()),
            ..LintOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        clean_report
            .findings
            .iter()
            .filter(|f| f.severity == "warning")
            .count(),
        0,
        "clean CRLF checkout must emit 0 lint warnings: {:?}",
        clean_report.findings
    );
    assert!(!clean_report.findings.iter().any(|f| f.kind == "code_stale"));

    // Same text written with LF on disk still normalizes to the same Git blob.
    fs::write(attr_dir.path().join("example.txt"), b"line one\nline two\n").unwrap();
    assert!(
        inspect_source_files_in_repo(attr_dir.path(), &pages).is_empty(),
        "same text with LF on disk must produce zero code_stale drifts"
    );

    // Real text edit (with CRLF) and real binary edit must both report `Modified`.
    fs::write(
        attr_dir.path().join("example.txt"),
        b"line one\r\nline three\r\n",
    )
    .unwrap();
    fs::write(
        attr_dir.path().join("assets/logo.bin"),
        b"\x89PNG\r\n\x1a\n\x00\x09\x09\x09\xff",
    )
    .unwrap();
    let dirty_drifts = inspect_source_files_in_repo(attr_dir.path(), &pages);
    let dirty_actual: Vec<_> = dirty_drifts
        .iter()
        .map(|d| (d.source_file.as_str(), d.status))
        .collect();
    assert_eq!(
        dirty_actual,
        [
            ("assets/logo.bin", CodeStaleStatus::Modified),
            ("example.txt", CodeStaleStatus::Modified),
        ]
    );

    let dirty_report = run_lint(
        &fx.store.reader,
        &fx.wiki,
        None,
        fx.ws,
        fx.proj,
        LintOptions {
            dry_run: true,
            use_llm: false,
            repo_root: Some(attr_dir.path().to_path_buf()),
            ..LintOptions::default()
        },
    )
    .await
    .unwrap();
    let stale: Vec<_> = dirty_report
        .findings
        .iter()
        .filter(|f| f.kind == "code_stale")
        .collect();
    assert_eq!(stale.len(), 2, "findings: {:?}", dirty_report.findings);
    assert_eq!(
        dirty_report
            .findings
            .iter()
            .filter(|f| f.severity == "warning")
            .count(),
        2
    );

    // Part 2: `core.autocrlf = true` without `.gitattributes`.
    let auto_dir = TempDir::new().unwrap();
    let auto_commit = {
        let init_repo = git2::Repository::init(auto_dir.path()).unwrap();
        init_repo
            .config()
            .unwrap()
            .set_bool("core.autocrlf", true)
            .unwrap();
        commit_blob_entries(
            &init_repo,
            &[("src/lib.rs", b"pub fn answer() -> u32 {\n    42\n}\n")],
            "commit lf source under autocrlf",
        )
    };
    fs::remove_file(auto_dir.path().join("src/lib.rs")).unwrap();
    let auto_repo = git2::Repository::open(auto_dir.path()).unwrap();
    auto_repo
        .checkout_head(Some(
            git2::build::CheckoutBuilder::new()
                .force()
                .update_index(true),
        ))
        .unwrap();
    assert_eq!(
        fs::read(auto_dir.path().join("src/lib.rs")).unwrap(),
        b"pub fn answer() -> u32 {\r\n    42\r\n}\r\n"
    );
    let auto_pages = [PageWithSourceFiles {
        path: "decisions/autocrlf.md".into(),
        title: "AutoCRLF".into(),
        tier: Tier::Semantic,
        kind: None,
        source_files: vec![PageSource {
            path: "src/lib.rs".into(),
            commit: auto_commit,
        }],
    }];
    assert!(
        inspect_source_files_in_repo(auto_dir.path(), &auto_pages).is_empty(),
        "clean core.autocrlf=true checkout must produce zero code_stale drifts"
    );
    fs::write(
        auto_dir.path().join("src/lib.rs"),
        b"pub fn answer() -> u32 {\r\n    43\r\n}\r\n",
    )
    .unwrap();
    let auto_dirty = inspect_source_files_in_repo(auto_dir.path(), &auto_pages);
    assert_eq!(auto_dirty.len(), 1);
    assert_eq!(auto_dirty[0].status, CodeStaleStatus::Modified);
}
