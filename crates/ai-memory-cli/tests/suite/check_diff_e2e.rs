//! End-to-end CLI tests for `ai-memory check-diff` and `ai-memory lint`
//! (`code_stale` + `GET /api/v1/source-files`) against a real git checkout and
//! authenticated server.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::e2e_support::{hermetic, start_serve};

const BIN: &str = env!("CARGO_BIN_EXE_ai-memory");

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

fn run_cli(
    data_dir: &Path,
    home: &Path,
    server_url: &str,
    token: &str,
    cwd: &Path,
    args: &[&str],
) -> (bool, String, String) {
    let mut cmd = hermetic(BIN);
    let out = cmd
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("AI_MEMORY_HOME", home)
        .env("AI_MEMORY_DATA_DIR", data_dir)
        .env("AI_MEMORY_SERVER_URL", server_url)
        .env("AI_MEMORY_AUTH_TOKEN", token)
        .env("AI_MEMORY_EMBEDDING_PROVIDER", "none")
        .env("RUST_LOG", "off")
        .args(args)
        .output()
        .expect("spawn ai-memory");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[tokio::test]
async fn check_diff_and_lint_end_to_end_against_git_checkout_and_authenticated_server() {
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    let home = root.path().join("home");
    fs::create_dir_all(&home).unwrap();

    // `init` mints the root bearer token so the server runs with auth enabled.
    let init_out = hermetic(BIN)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("AI_MEMORY_HOME", &home)
        .env("AI_MEMORY_DATA_DIR", &data_dir)
        .arg("init")
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    let token = fs::read_to_string(data_dir.join("auth-tokens/default"))
        .unwrap()
        .trim()
        .to_owned();

    let client = reqwest::Client::new();
    let (_server, base_url) = start_serve(&client, &root.path().join("serve.log"), |port| {
        let mut cmd = hermetic(BIN);
        cmd.current_dir(root.path())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("AI_MEMORY_HOME", &home)
            .env("AI_MEMORY_DATA_DIR", &data_dir)
            .env("AI_MEMORY_EMBEDDING_PROVIDER", "none")
            .env("AI_MEMORY_BACKFILL_ON_START", "false")
            .env("AI_MEMORY_AUTO_IMPROVE__SCHEDULER__ENABLED", "false")
            .env("RUST_LOG", "off")
            .args([
                "serve",
                "--transport",
                "http",
                "--enable-api",
                "--no-watcher",
                "--bind",
            ])
            .arg(format!("127.0.0.1:{port}"));
        cmd
    })
    .await;

    // Live server auth check: anonymous GET /api/v1/source-files is refused 401.
    let anon = client
        .get(format!(
            "{base_url}/api/v1/source-files?workspace=acme&project=demo"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Build a real throwaway git repository with `.ai-memory.toml`.
    let repo_dir = root.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    let repo = git2::Repository::init(&repo_dir).unwrap();
    let c1 = commit_files(
        &repo,
        &[
            ("src/db.rs", "pub const POOL: usize = 4;\n"),
            ("src/http.rs", "pub const TIMEOUT: u64 = 10;\n"),
            ("src/guide.rs", "pub const VERSION: u32 = 1;\n"),
            ("src/obsolete.rs", "pub fn drop_me() {}\n"),
        ],
        "initial commit",
    );
    // Leave `.ai-memory.toml` untracked so the test also proves untracked marker
    // files do not block `HEAD~1..HEAD` fallback when tracked files are clean.
    fs::write(
        repo_dir.join(".ai-memory.toml"),
        "workspace = \"acme\"\nproject = \"demo\"\n",
    )
    .unwrap();

    // Seed 4 pages via MCP `memory_write_page` (including an ESC sequence in a
    // note title to verify `check-diff` human output neutralizes terminal controls).
    let mcp_write = |arguments: Value| {
        let client = client.clone();
        let base_url = base_url.clone();
        let token = token.clone();
        async move {
            let resp = client
                .post(format!("{base_url}/mcp"))
                .bearer_auth(&token)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "memory_write_page",
                        "arguments": arguments
                    }
                }))
                .send()
                .await
                .unwrap();
            assert!(resp.status().is_success(), "mcp status: {}", resp.status());
            let body: Value = resp.json().await.unwrap();
            assert!(body.get("error").is_none(), "mcp error: {body}");
        }
    };

    mcp_write(json!({
        "workspace": "acme",
        "project": "demo",
        "path": "notes/guide.md",
        "title": "Guide \u{001b}[31mred\u{001b}[0m",
        "body": "# Guide\n\nOverview.",
        "kind": "note",
        "source_files": [{ "path": "src/guide.rs", "commit": c1 }]
    }))
    .await;
    mcp_write(json!({
        "workspace": "acme",
        "project": "demo",
        "path": "gotchas/retry.md",
        "title": "Retry timeout gotcha",
        "body": "# Retry timeout\n\nWatch timeouts.",
        "kind": "gotcha",
        "source_files": [
            { "path": "src/http.rs", "commit": c1 },
            { "path": "src/obsolete.rs", "commit": c1 }
        ]
    }))
    .await;
    mcp_write(json!({
        "workspace": "acme",
        "project": "demo",
        "path": "decisions/pool.md",
        "title": "Connection pool size",
        "body": "# Pool\n\nFour readers.",
        "kind": "decision",
        "source_files": [{ "path": "src/db.rs", "commit": c1 }]
    }))
    .await;
    mcp_write(json!({
        "workspace": "acme",
        "project": "demo",
        "path": "_rules/sql.md",
        "title": "Single writer SQL rule",
        "body": "# SQL rule\n\nUse WriterHandle.",
        "kind": "rule",
        "source_files": [{ "path": "src/db.rs", "commit": c1 }]
    }))
    .await;

    // Commit c2 modifying all 3 files and deleting `src/obsolete.rs` (clean tracked workdir -> HEAD~1..HEAD fallback).
    fs::remove_file(repo_dir.join("src/obsolete.rs")).unwrap();
    {
        let mut idx = repo.index().unwrap();
        idx.remove_path(Path::new("src/obsolete.rs")).unwrap();
        idx.write().unwrap();
    }
    let c2 = commit_files(
        &repo,
        &[
            ("src/db.rs", "pub const POOL: usize = 8;\n"),
            ("src/http.rs", "pub const TIMEOUT: u64 = 30;\n"),
            ("src/guide.rs", "pub const VERSION: u32 = 2;\n"),
        ],
        "bump constants and remove obsolete",
    );

    // 1. `check-diff --repo <dir> --json` from outside `<dir>` resolves `.ai-memory.toml`
    //    and sorts `_rules/`, `decisions/`, `gotchas/` ahead of `notes/`.
    let outside = root.path();
    let (ok, stdout, stderr) = run_cli(
        &data_dir,
        &home,
        &base_url,
        &token,
        outside,
        &["check-diff", "--repo", repo_dir.to_str().unwrap(), "--json"],
    );
    assert!(ok, "check-diff --json failed: {stderr}");
    let parsed: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        parsed["changed_files"],
        json!([
            "src/db.rs",
            "src/guide.rs",
            "src/http.rs",
            "src/obsolete.rs"
        ])
    );
    let match_paths: Vec<&str> = parsed["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        match_paths,
        vec![
            "_rules/sql.md",
            "decisions/pool.md",
            "gotchas/retry.md",
            "notes/guide.md"
        ],
        "matches must sort _rules/, decisions/, gotchas/ first: {parsed}"
    );
    assert_eq!(
        parsed["matches"][2]["matched_source_files"],
        json!(["src/http.rs", "src/obsolete.rs"])
    );

    // 2. Human output (English and pt-BR) neutralizes ESC control bytes in page titles.
    let (ok_human, human_en, stderr_en) = run_cli(
        &data_dir,
        &home,
        &base_url,
        &token,
        &repo_dir,
        &["check-diff"],
    );
    assert!(ok_human, "check-diff human failed: {stderr_en}");
    assert!(
        human_en.contains("4 memory page(s) match 4 changed file(s):"),
        "{human_en}"
    );
    assert!(
        !human_en.contains('\u{001b}'),
        "ESC must be neutralized: {human_en:?}"
    );

    let (ok_pt, human_pt, stderr_pt) = run_cli(
        &data_dir,
        &home,
        &base_url,
        &token,
        &repo_dir,
        &["--language", "pt-BR", "check-diff"],
    );
    assert!(ok_pt, "check-diff pt-BR failed: {stderr_pt}");
    assert!(
        human_pt.contains("4 página(s) de memória correspondem a 4 arquivo(s) alterado(s):"),
        "{human_pt}"
    );

    // 3. Uncommitted working-tree edit diffs `HEAD` to workdir+index (ignoring HEAD~1..HEAD),
    //    while `--base <c1>` still covers all changes since `c1`.
    fs::write(
        repo_dir.join("src/http.rs"),
        "pub const TIMEOUT: u64 = 45;\n",
    )
    .unwrap();
    let (ok_dirty, dirty_json, _) = run_cli(
        &data_dir,
        &home,
        &base_url,
        &token,
        &repo_dir,
        &["check-diff", "--json"],
    );
    assert!(ok_dirty);
    let dirty: Value = serde_json::from_str(&dirty_json).unwrap();
    assert_eq!(dirty["changed_files"], json!(["src/http.rs"]));
    assert_eq!(dirty["matches"].as_array().unwrap().len(), 1);
    assert_eq!(dirty["matches"][0]["path"], "gotchas/retry.md");

    let (ok_base, base_json, _) = run_cli(
        &data_dir,
        &home,
        &base_url,
        &token,
        &repo_dir,
        &["check-diff", "--base", &c1, "--json"],
    );
    assert!(ok_base);
    let since_c1: Value = serde_json::from_str(&base_json).unwrap();
    assert_eq!(since_c1["matches"].as_array().unwrap().len(), 4);

    // 4. `ai-memory lint --repo <dir> --no-llm --dry-run` computes `CodeStaleDrift`
    //    client-side via `git2` and surfaces `code_stale` findings from `/admin/lint`.
    fs::remove_file(repo_dir.join("src/guide.rs")).unwrap();
    let mut index = repo.index().unwrap();
    index.remove_path(Path::new("src/guide.rs")).unwrap();
    index.write().unwrap();
    let (ok_lint, lint_out, lint_err) = run_cli(
        &data_dir,
        &home,
        &base_url,
        &token,
        outside,
        &[
            "lint",
            "--repo",
            repo_dir.to_str().unwrap(),
            "--no-llm",
            "--dry-run",
        ],
    );
    assert!(ok_lint, "lint --repo failed: {lint_err}");
    let lint_json: Value = serde_json::from_str(&lint_out).unwrap();
    let code_stale_findings: Vec<&Value> = lint_json["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["kind"] == "code_stale")
        .collect();
    // Four pages: three modified references and two missing files.
    assert_eq!(code_stale_findings.len(), 5, "{lint_json}");
    let guide_drift = code_stale_findings
        .iter()
        .find(|finding| finding["pages"] == json!(["notes/guide.md"]))
        .unwrap();
    assert!(
        guide_drift["message"].as_str().unwrap().contains("missing"),
        "{guide_drift}"
    );

    // 5. Running `ai-memory lint` outside a git repository degrades gracefully.
    let non_git = TempDir::new().unwrap();
    let (ok_nongit, nongit_out, nongit_err) = run_cli(
        &data_dir,
        &home,
        &base_url,
        &token,
        non_git.path(),
        &[
            "lint",
            "--workspace",
            "acme",
            "--project",
            "demo",
            "--no-llm",
            "--dry-run",
        ],
    );
    assert!(
        ok_nongit,
        "non-git lint must degrade gracefully: {nongit_err}"
    );
    let nongit_json: Value = serde_json::from_str(&nongit_out).unwrap();
    assert!(nongit_json["findings"].is_array());

    // 6. A topic branched from c1 changes only the guide. The three-dot diff
    //    excludes changes made solely on the other branch (c2).
    repo.set_head_detached(git2::Oid::from_str(&c1).unwrap())
        .unwrap();
    repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
        .unwrap();
    commit_files(
        &repo,
        &[("src/guide.rs", "pub const VERSION: u32 = 3;\n")],
        "update guide on topic",
    );

    let check_range = |range: &str| {
        let (ok, stdout, stderr) = run_cli(
            &data_dir,
            &home,
            &base_url,
            &token,
            &repo_dir,
            &["check-diff", "--base", range, "--json"],
        );
        assert!(ok, "check-diff --base {range} failed: {stderr}");
        serde_json::from_str::<Value>(&stdout).unwrap()
    };
    let two_dot = check_range(&format!("{c2}..HEAD"));
    assert_eq!(two_dot["changed_files"], parsed["changed_files"]);

    let three_dot = check_range(&format!("{c2}...HEAD"));
    assert_eq!(three_dot["changed_files"], json!(["src/guide.rs"]));
    let matched = three_dot["matches"].as_array().unwrap();
    assert_eq!(matched.len(), 1, "{three_dot}");
    assert_eq!(matched[0]["path"], "notes/guide.md");

    // Omitted right-hand side (`c2...`) defaults to `HEAD`.
    let three_dot_shorthand = check_range(&format!("{c2}..."));
    assert_eq!(three_dot_shorthand, three_dot);

    // Unrelated/orphan commits have no merge base: three-dot range exits non-zero
    // with localized `RepoDiffError::InvalidRevision` (`no merge base found`).
    let orphan_sig = git2::Signature::now("Test", "test@example.com").unwrap();
    let head_tree = repo.head().unwrap().peel_to_tree().unwrap();
    let orphan = repo
        .commit(
            None,
            &orphan_sig,
            &orphan_sig,
            "unrelated root",
            &head_tree,
            &[],
        )
        .unwrap()
        .to_string();
    let orphan_range = format!("{orphan}...HEAD");
    let (ok_orphan_en, out_orphan_en, err_orphan_en) = run_cli(
        &data_dir,
        &home,
        &base_url,
        &token,
        &repo_dir,
        &["check-diff", "--base", &orphan_range, "--json"],
    );
    assert!(
        !ok_orphan_en,
        "orphan three-dot range must fail cleanly: stdout={out_orphan_en} stderr={err_orphan_en}"
    );
    assert!(
        err_orphan_en.contains(&format!("invalid git revision `{orphan_range}`:"))
            && err_orphan_en.contains("no merge base found"),
        "expected localized English InvalidRevision on stderr, got: {err_orphan_en}"
    );

    let (ok_orphan_pt, out_orphan_pt, err_orphan_pt) = run_cli(
        &data_dir,
        &home,
        &base_url,
        &token,
        &repo_dir,
        &[
            "--language",
            "pt-BR",
            "check-diff",
            "--base",
            &orphan_range,
            "--json",
        ],
    );
    assert!(
        !ok_orphan_pt,
        "orphan three-dot range (pt-BR) must fail cleanly: stdout={out_orphan_pt} stderr={err_orphan_pt}"
    );
    assert!(
        err_orphan_pt.contains(&format!("revisão git inválida `{orphan_range}`:"))
            && err_orphan_pt.contains("no merge base found"),
        "expected localized pt-BR InvalidRevision on stderr, got: {err_orphan_pt}"
    );
}
