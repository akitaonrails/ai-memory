//! The wiki half of `redact --rescrub` (#3279): hook event ledgers, which
//! have no index row and no git copy, are rewritten line by line in place;
//! the git history is only scanned, so the report can say where old text
//! still lives.
//!
//! The canary goes in through a wiki whose sanitizer does not know it and is
//! found by one carrying a new `extra_patterns` rule, the upgrade an operator
//! makes after a leak.

use ai_memory_core::{
    ActorContext, PagePath, ProjectId, SanitizeConfig, Sanitizer, Tier, WorkspaceId,
};
use ai_memory_store::Store;
use ai_memory_wiki::{FileRescrub, Wiki, WritePageRequest};
use tempfile::TempDir;

const CANARY: &str = "CANARY-legacy-0123456789";

struct Fixture {
    _tmp: TempDir,
    /// Captures as-is: it does not know the canary.
    before: Wiki,
    /// The same wiki after the rule was added.
    after: Wiki,
    ws: WorkspaceId,
    proj: ProjectId,
    other: ProjectId,
}

async fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let ws = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let proj = store
        .writer
        .get_or_create_project(ws, "a", None)
        .await
        .unwrap();
    let other = store
        .writer
        .get_or_create_project(ws, "b", None)
        .await
        .unwrap();
    let before = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    let rule = Sanitizer::new(&SanitizeConfig {
        extra_patterns: vec!["CANARY-[a-z]+-[0-9]+".into()],
        allowlist: Vec::new(),
    })
    .unwrap();
    let after = before.clone().with_sanitizer(rule);
    for project in [proj, other] {
        std::fs::create_dir_all(before.project_root(ws, project)).unwrap();
    }
    Fixture {
        _tmp: tmp,
        before,
        after,
        ws,
        proj,
        other,
    }
}

fn put(fx: &Fixture, project: ProjectId, name: &str, body: &str) -> std::path::PathBuf {
    let path = fx.before.project_root(fx.ws, project).join(name);
    std::fs::write(&path, body).unwrap();
    path
}

fn ledger(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|line| format!("## [2025-01-03T10:00:00Z] user-prompt | {line}\n"))
        .collect()
}

#[tokio::test]
async fn ledgers_are_previewed_then_rewritten_line_by_line_and_nothing_else_is_touched() {
    let fx = fixture().await;
    let rotated = put(
        &fx,
        fx.proj,
        "log-2025-01.md",
        &ledger(&["clean before", &format!("export K={CANARY}"), "clean after"]),
    );
    let unrotated = put(&fx, fx.proj, "log.md", &ledger(&[&format!("k {CANARY}")]));
    // Named like a ledger, but prose: not a ledger, so never rewritten here.
    let prose_text = format!("# Notes\n\nmentions {CANARY}\n");
    let prose = put(&fx, fx.proj, "log-2025-02.md", &prose_text);
    let foreign_text = ledger(&[&format!("other {CANARY}")]);
    let foreign = put(&fx, fx.other, "log-2025-01.md", &foreign_text);
    let rotated_before = std::fs::read_to_string(&rotated).unwrap();

    let preview = fx
        .after
        .rescrub_event_ledgers(fx.ws, fx.proj, false)
        .await
        .unwrap();
    let names: Vec<&str> = preview.iter().map(|(f, _)| f.path.as_str()).collect();
    assert_eq!(names, vec!["log-2025-01.md", "log.md"]);
    assert!(
        preview
            .iter()
            .all(|(f, rewritten)| f.lines == 1 && f.kinds["custom"] == 1 && !rewritten)
    );
    assert_eq!(
        std::fs::read_to_string(&rotated).unwrap(),
        rotated_before,
        "a preview must not write"
    );

    let applied = fx
        .after
        .rescrub_event_ledgers(fx.ws, fx.proj, true)
        .await
        .unwrap();
    let applied_files: Vec<&FileRescrub> = applied.iter().map(|(f, _)| f).collect();
    let preview_files: Vec<&FileRescrub> = preview.iter().map(|(f, _)| f).collect();
    assert_eq!(
        applied_files, preview_files,
        "apply reports what the preview found"
    );
    assert!(
        applied.iter().all(|(_, rewritten)| *rewritten),
        "{applied:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&rotated).unwrap(),
        ledger(&["clean before", "export K=[REDACTED:custom]", "clean after"]),
        "only the matching line changes, byte for byte"
    );
    assert!(
        !std::fs::read_to_string(&unrotated)
            .unwrap()
            .contains(CANARY)
    );
    assert_eq!(std::fs::read_to_string(&prose).unwrap(), prose_text);
    assert_eq!(std::fs::read_to_string(&foreign).unwrap(), foreign_text);

    // An append after the rewrite lands in the rewritten file.
    fx.before
        .append_under_project(
            fx.ws,
            fx.proj,
            "log-2025-01.md",
            b"## [2025-01-04T00:00:00Z] stop | late\n",
        )
        .unwrap();
    assert!(
        std::fs::read_to_string(&rotated)
            .unwrap()
            .ends_with("| late\n")
    );
    let rerun: Vec<(FileRescrub, bool)> = fx
        .after
        .rescrub_event_ledgers(fx.ws, fx.proj, true)
        .await
        .unwrap();
    assert!(rerun.is_empty(), "{rerun:?}");
}

/// A ledger that is a symbolic link is never followed: the rewrite must not
/// reach a file outside the project.
#[cfg(unix)]
#[tokio::test]
async fn a_linked_ledger_is_not_followed() {
    let fx = fixture().await;
    let outside = fx._tmp.path().join("outside.md");
    let text = ledger(&[&format!("k {CANARY}")]);
    std::fs::write(&outside, &text).unwrap();
    std::os::unix::fs::symlink(
        &outside,
        fx.before
            .project_root(fx.ws, fx.proj)
            .join("log-2025-03.md"),
    )
    .unwrap();
    let _ = fx.after.rescrub_event_ledgers(fx.ws, fx.proj, true).await;
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), text);
}

fn page(fx: &Fixture, proj: ProjectId, body: &str) -> WritePageRequest {
    WritePageRequest {
        workspace_id: fx.ws,
        project_id: proj,
        path: PagePath::new("notes/deploy.md").unwrap(),
        frontmatter: serde_json::Value::Null,
        body: body.into(),
        tier: Tier::Semantic,
        pinned: false,
        title: None,
        admission_ctx: None,
        author_id: None,
        actor: ActorContext::anonymous(),
        evidence: Vec::new(),
        trust_class: None,
    }
}

/// After the live page is clean, the commit that held the old version still
/// does, and the scan says which path; another project's directory and a
/// clean history report nothing.
#[tokio::test]
async fn the_history_scan_finds_a_value_only_old_commits_still_hold() {
    let fx = fixture().await;
    fx.before
        .write_page(page(&fx, fx.proj, &format!("uses {CANARY}")))
        .await
        .unwrap();
    fx.before.commit_all_async("v1").await.unwrap();
    fx.after
        .write_page(page(&fx, fx.proj, "uses nothing now"))
        .await
        .unwrap();
    fx.after.commit_all_async("v2").await.unwrap();
    fx.before
        .write_page(page(&fx, fx.other, "clean"))
        .await
        .unwrap();
    fx.before.commit_all_async("other").await.unwrap();

    let scan = fx
        .after
        .scan_history_for_redaction(Some((fx.ws, fx.proj)), 1_000)
        .await
        .unwrap();
    assert_eq!(
        scan.paths,
        vec![format!("{}/{}/notes/deploy.md", fx.ws, fx.proj)]
    );
    assert!(!scan.truncated);
    assert!(scan.commits >= 2, "{scan:?}");

    let other = fx
        .after
        .scan_history_for_redaction(Some((fx.ws, fx.other)), 1_000)
        .await
        .unwrap();
    assert!(other.paths.is_empty(), "{other:?}");
    let everything = fx
        .after
        .scan_history_for_redaction(None, 1_000)
        .await
        .unwrap();
    assert_eq!(everything.paths, scan.paths);
    let capped = fx.after.scan_history_for_redaction(None, 1).await.unwrap();
    assert!(capped.truncated, "a capped walk must say so");
}

/// A renamed directory keeps its git tree id, so the scan must not take the
/// old name for a directory it has already read.
#[tokio::test]
async fn the_history_scan_finds_a_value_in_the_old_name_of_a_renamed_directory() {
    let fx = fixture().await;
    let root = fx.before.project_root(fx.ws, fx.proj);
    std::fs::create_dir_all(root.join("notes").join(CANARY)).unwrap();
    std::fs::write(root.join("notes").join(CANARY).join("a.md"), "clean\n").unwrap();
    fx.before.commit_all_async("first").await.unwrap();
    std::fs::rename(root.join("notes").join(CANARY), root.join("notes/clean")).unwrap();
    fx.before.commit_all_async("renamed").await.unwrap();

    let found = fx
        .after
        .scan_history_for_redaction(Some((fx.ws, fx.proj)), 1_000)
        .await
        .unwrap();
    assert_eq!(
        found.paths,
        [format!("{}/{}/notes/{CANARY}/a.md", fx.ws, fx.proj)]
    );
}

/// Git stores equal contents once, so a page renamed without a change and a
/// copy in another project share one version. Every path that held it is
/// listed, and the version is still read only once.
#[tokio::test]
async fn the_history_scan_lists_every_path_that_held_the_same_version() {
    let fx = fixture().await;
    let body = format!("uses {CANARY}\n");
    let old = put(&fx, fx.proj, "old.md", &body);
    fx.before.commit_all_async("first").await.unwrap();
    std::fs::rename(&old, old.with_file_name("new.md")).unwrap();
    put(&fx, fx.other, "copy.md", &body);
    // Control: equal contents that do not match stay out of the list.
    put(&fx, fx.other, "clean.md", "clean\n");
    put(&fx, fx.other, "clean-copy.md", "clean\n");
    fx.before.commit_all_async("second").await.unwrap();

    let in_project = |project: ProjectId, name: &str| format!("{}/{project}/{name}", fx.ws);
    let scan = |scope| fx.after.scan_history_for_redaction(scope, 1_000);
    let own = scan(Some((fx.ws, fx.proj))).await.unwrap();
    let renamed = ["new.md", "old.md"].map(|name| in_project(fx.proj, name));
    assert_eq!(own.paths, renamed);
    assert_eq!(own.blobs, 1, "{own:?}");

    let everything = scan(None).await.unwrap();
    let mut expected = own.paths;
    expected.push(in_project(fx.other, "copy.md"));
    expected.sort();
    assert_eq!(everything.paths, expected);
}

/// Git also keeps names: the path of a page, and the checkpoint message that
/// repeats it, outlive the page itself. A scoped scan reports neither for
/// another project.
#[tokio::test]
async fn the_history_scan_finds_a_value_in_a_deleted_file_name_and_a_commit_message() {
    let fx = fixture().await;
    let name = format!("ops/{CANARY}.md");
    let mut leaky = page(&fx, fx.proj, "clean");
    leaky.path = PagePath::new(&name).unwrap();
    // The same bytes under a clean name, committed first: a version already
    // read must not hide the second name it is stored under.
    fx.before
        .write_page(page(&fx, fx.proj, "clean"))
        .await
        .unwrap();
    fx.before.commit_all_async("clean").await.unwrap();
    let root = fx.before.project_root(fx.ws, fx.proj);
    let same = std::fs::read(root.join("notes/deploy.md")).unwrap();
    fx.before.write_page(leaky).await.unwrap();
    std::fs::write(root.join(&name), same).unwrap();
    let message = format!("write-page: {name}");
    let commit = fx.before.commit_all_async(message).await.unwrap().unwrap();
    std::fs::remove_file(root.join(&name)).unwrap();
    fx.before.commit_all_async("deleted").await.unwrap();
    fx.before
        .write_page(page(&fx, fx.other, "clean"))
        .await
        .unwrap();
    fx.before.commit_all_async("other").await.unwrap();

    let expected = vec![
        format!("{}/{}/{name}", fx.ws, fx.proj),
        format!("commit {commit}"),
    ];
    let scan = |scope| fx.after.scan_history_for_redaction(scope, 1_000);
    for scope in [Some((fx.ws, fx.proj)), None] {
        let found = scan(scope).await.unwrap();
        assert_eq!(found.paths, expected, "{scope:?}");
    }
    let other = scan(Some((fx.ws, fx.other))).await.unwrap();
    assert!(other.paths.is_empty(), "{other:?}");
}

/// A byte that is not UTF-8 must not hide a credential on the same line, in
/// a ledger or in git history: either would let a run report `complete`
/// while the value is still on disk.
#[tokio::test]
async fn a_line_with_invalid_utf8_is_still_scanned_and_redacted() {
    let fx = fixture().await;
    // Past the shared ledger gate's 8 KiB prefix, which (by design) treats
    // invalid UTF-8 at the top of a file as "not a ledger".
    let clean = ledger(&["clean"; 200]);
    assert!(clean.len() > ai_memory_core::log_ledger::GATE_PREFIX_BYTES);
    let mut body = clean.clone().into_bytes();
    body.extend_from_slice(b"## [2025-01-03T10:00:00Z] user-prompt | \xff\xfe k=");
    body.extend_from_slice(CANARY.as_bytes());
    body.extend_from_slice(b"\n");
    let path = fx
        .before
        .project_root(fx.ws, fx.proj)
        .join("log-2025-01.md");
    std::fs::write(&path, &body).unwrap();

    let found = fx
        .after
        .rescrub_event_ledgers(fx.ws, fx.proj, false)
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0.lines, 1);

    fx.after
        .rescrub_event_ledgers(fx.ws, fx.proj, true)
        .await
        .unwrap();
    let after = std::fs::read(&path).unwrap();
    assert!(
        !after.windows(CANARY.len()).any(|w| w == CANARY.as_bytes()),
        "{}",
        String::from_utf8_lossy(&after)
    );
    assert!(String::from_utf8_lossy(&after).contains("[REDACTED:custom]"));
    // The clean line keeps its bytes.
    assert!(after.starts_with(clean.as_bytes()));

    // Git history: a committed version with an invalid byte beside the value.
    let page = fx.before.project_root(fx.ws, fx.proj).join("notes.md");
    let mut bytes = b"\xff\xfe ".to_vec();
    bytes.extend_from_slice(CANARY.as_bytes());
    std::fs::write(&page, bytes).unwrap();
    fx.before.commit_all_async("binary-ish").await.unwrap();
    let scan = fx
        .after
        .scan_history_for_redaction(Some((fx.ws, fx.proj)), 1000)
        .await
        .unwrap();
    assert!(
        scan.paths.iter().any(|p| p.ends_with("notes.md")),
        "{scan:?}"
    );
}

/// A ledger whose rewrite fails stays in the result, marked not rewritten
/// with its matches counted, and the call still succeeds: the failure has to
/// reach the report. On Windows CI the rewrite failed this way for every
/// ledger (#3279), and the error took the project's whole file list with it,
/// so the ledger silently vanished from the report.
#[tokio::test]
async fn a_ledger_whose_rewrite_fails_is_reported_not_rewritten() {
    let fx = fixture().await;
    let text = ledger(&["clean", &format!("export K={CANARY}")]);
    let path = put(&fx, fx.proj, "log-2025-01.md", &text);
    let dir = fx.before.project_root(fx.ws, fx.proj);

    // Make the replace fail: on Unix the staging file cannot be created in a
    // read-only directory; on Windows a handle that does not share delete
    // blocks the rename over the ledger.
    #[cfg(unix)]
    let original = std::fs::metadata(&dir).unwrap().permissions();
    #[cfg(unix)]
    {
        let mut locked = original.clone();
        locked.set_readonly(true);
        std::fs::set_permissions(&dir, locked).unwrap();
    }
    #[cfg(windows)]
    let lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x0000_0001 | 0x0000_0002) // FILE_SHARE_READ | FILE_SHARE_WRITE
            .open(&path)
            .unwrap()
    };
    // Root ignores directory permissions: there is nothing to provoke.
    let provoked = tempfile::tempfile_in(&dir).is_err();
    let result = fx.after.rescrub_event_ledgers(fx.ws, fx.proj, true).await;
    #[cfg(unix)]
    std::fs::set_permissions(&dir, original).unwrap();
    #[cfg(windows)]
    drop(lock);
    if !provoked && cfg!(unix) {
        return;
    }

    let found = result.expect("a failed rewrite is reported, not raised");
    assert_eq!(found.len(), 1, "{found:?}");
    let (file, rewritten) = &found[0];
    assert_eq!(file.path, "log-2025-01.md");
    assert!(!rewritten, "{found:?}");
    assert_eq!(file.lines, 1);
    assert_eq!(file.kinds["custom"], 1);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}
