//! `ai-memory redact --rescrub` through the shipped binary (#3279): a page is
//! written while the server's rules do not know the canary, the operator adds
//! an `[sanitize].extra_patterns` rule and restarts, and the command finds and
//! then removes every stored copy. This is the path an operator actually
//! takes, so it proves the configured sanitizer reaches the admin route and
//! that the CLI output never echoes the value. A second run removes one
//! exact value no rule knows, piped to `--value-stdin`, and proves it never
//! reaches argv, the output or the server log.

/// Starts the server twice: seconds, so the slow tier.
mod slow {
    use std::io::Write as _;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use crate::e2e_support::{ServerGuard, hermetic, run_cli, start_serve};

    const BIN: &str = env!("CARGO_BIN_EXE_ai-memory");
    const CANARY: &str = "CANARY-legacy-0123456789";
    const TOKEN: &str = "redact-e2e-root-bearer-0123456789abcdef";

    fn base_command(root: &Path) -> Command {
        let mut cmd = hermetic(BIN);
        cmd.env("HOME", root)
            .env("USERPROFILE", root)
            .env("AI_MEMORY_HOME", root)
            .env("AI_MEMORY_DATA_DIR", root.join("data"))
            .env("AI_MEMORY_EMBEDDING_PROVIDER", "none")
            .env("AI_MEMORY_BACKFILL_ON_START", "false")
            .current_dir(root);
        cmd
    }

    async fn serve(client: &reqwest::Client, root: &Path) -> (ServerGuard, String) {
        start_serve(client, &root.join("serve.log"), |port| {
            let mut cmd = base_command(root);
            cmd.args([
                "serve",
                "--transport",
                "http",
                "--bind",
                &format!("127.0.0.1:{port}"),
                "--no-watcher",
            ]);
            cmd
        })
        .await
    }

    fn cli(root: &Path, base: &str, args: &[&str]) -> String {
        run_cli(args, &root.join("data"), root, Some(root), base)
    }

    /// `ai-memory redact …` with optional piped standard input, returning the
    /// exit code and both streams: the command exits 3 when a copy may remain.
    fn redact(
        root: &Path,
        base: &str,
        token: Option<&str>,
        args: &[&str],
        stdin: Option<&str>,
    ) -> (i32, String) {
        let mut cmd = hermetic(BIN);
        cmd.arg("redact")
            .args(args)
            .current_dir(root)
            .env("AI_MEMORY_DATA_DIR", root.join("data"))
            .env("AI_MEMORY_HOME", root)
            .env("AI_MEMORY_SERVER_URL", base)
            .env("AI_MEMORY_EMBEDDING_PROVIDER", "none")
            .env("RUST_LOG", "off")
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(token) = token {
            cmd.env("AI_MEMORY_AUTH_TOKEN", token);
        }
        let mut child = cmd.spawn().unwrap();
        if let Some(input) = stdin {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), text)
    }

    fn page(root: &Path, base: &str) -> String {
        cli(
            root,
            base,
            &[
                "read-page",
                "--workspace",
                "default",
                "--project",
                "redact-e2e",
                "--path",
                "notes/deploy.md",
            ],
        )
    }

    #[tokio::test]
    async fn rescrub_finds_and_redacts_a_value_captured_before_the_rule_existed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("data")).unwrap();
        let client = reqwest::Client::new();

        {
            let (_server, base) = serve(&client, root).await;
            for version in ["v1", "v2"] {
                cli(
                    root,
                    &base,
                    &[
                        "write-page",
                        "--workspace",
                        "default",
                        "--project",
                        "redact-e2e",
                        "--path",
                        "notes/deploy.md",
                        "--body",
                        &format!("{version} uses {CANARY}"),
                    ],
                );
            }
            assert!(
                page(root, &base).contains(CANARY),
                "control: captured as-is"
            );
        }

        // The operator adds the rule and restarts the server.
        std::fs::write(
            root.join("data/config.toml"),
            "[sanitize]\nextra_patterns = [\"CANARY-[a-z]+-[0-9]+\"]\n",
        )
        .unwrap();
        let (_server, base) = serve(&client, root).await;

        let (code, preview) = redact(root, &base, None, &["--rescrub"], None);
        assert_eq!(code, 3, "matches found: a copy remains: {preview}");
        assert!(
            !preview.contains(CANARY),
            "the preview leaked the value: {preview}"
        );
        assert!(preview.contains("notes/deploy.md"), "{preview}");
        assert!(preview.contains("--confirm"), "{preview}");
        assert!(
            page(root, &base).contains(CANARY),
            "a preview must not write"
        );

        let (code, applied) = redact(
            root,
            &base,
            None,
            &["--rescrub", "--confirm", "--compact", "--json"],
            None,
        );
        assert!(!applied.contains(CANARY), "{applied}");
        let report: serde_json::Value = serde_json::from_str(&applied).unwrap();
        assert_eq!(report["remaining"]["rows"], 0, "{report}");
        assert!(report["compaction"].is_object(), "{report}");
        // Whatever is left is only what the command cannot rewrite, and the
        // exit status says so.
        for reason in report["incomplete"].as_array().unwrap() {
            assert!(
                reason == "git_history" || reason == "git_history_unscanned",
                "{report}"
            );
        }
        assert_eq!(code, if report["complete"] == true { 0 } else { 3 });
        let body = page(root, &base);
        assert!(
            !body.contains(CANARY) && body.contains("[REDACTED:custom]"),
            "{body}"
        );

        let (_, again) = redact(
            root,
            &base,
            None,
            &["--rescrub", "--confirm", "--json"],
            None,
        );
        let again: serde_json::Value = serde_json::from_str(&again).unwrap();
        for table in again["tables"].as_array().unwrap() {
            assert_eq!(table["rows_redacted"], 0, "{again}");
        }
    }

    #[tokio::test]
    async fn value_stdin_removes_one_exact_value_and_never_shows_it() {
        const VALUE: &str = "hunter2-legacy-credential-value";
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("data")).unwrap();
        let client = reqwest::Client::new();
        let (_server, base) = start_serve(&client, &root.join("serve.log"), |port| {
            let mut cmd = base_command(root);
            cmd.env("AI_MEMORY_AUTH_TOKEN", TOKEN).args([
                "serve",
                "--transport",
                "http",
                "--bind",
                &format!("127.0.0.1:{port}"),
                "--no-watcher",
            ]);
            cmd
        })
        .await;
        let mut write = hermetic(BIN);
        let out = write
            .args([
                "write-page",
                "--workspace",
                "default",
                "--project",
                "redact-e2e",
                "--path",
                "notes/vault.md",
                "--body",
                &format!("vault password {VALUE}"),
            ])
            .current_dir(root)
            .env("AI_MEMORY_DATA_DIR", root.join("data"))
            .env("AI_MEMORY_HOME", root)
            .env("AI_MEMORY_SERVER_URL", &base)
            .env("AI_MEMORY_AUTH_TOKEN", TOKEN)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");

        // Without the root bearer the value is refused, and not echoed.
        let (code, text) = redact(
            root,
            &base,
            None,
            &["--rescrub", "--value-stdin"],
            Some(&format!("{VALUE}\n")),
        );
        assert_ne!(code, 0, "{text}");
        assert_ne!(code, 3, "a refusal is an error, not a report: {text}");
        assert!(!text.contains(VALUE), "{text}");
        // A value too short to search for safely: refused without an echo.
        let (code, text) = redact(
            root,
            &base,
            Some(TOKEN),
            &["--rescrub", "--value-stdin"],
            Some("hunter\n"),
        );
        assert_eq!(code, 1, "{text}");
        assert!(
            !text.contains("hunter\n") && !text.contains(": hunter"),
            "{text}"
        );

        let (code, preview) = redact(
            root,
            &base,
            Some(TOKEN),
            &["--rescrub", "--value-stdin"],
            Some(&format!("{VALUE}\n")),
        );
        assert_eq!(code, 3, "{preview}");
        assert!(preview.contains("notes/vault.md"), "{preview}");
        assert!(preview.contains("--value-stdin"), "{preview}");
        assert!(!preview.contains(VALUE), "{preview}");

        let (_, applied) = redact(
            root,
            &base,
            Some(TOKEN),
            &[
                "--rescrub",
                "--value-stdin",
                "--confirm",
                "--compact",
                "--json",
            ],
            Some(&format!("{VALUE}\n")),
        );
        assert!(!applied.contains(VALUE), "{applied}");
        let report: serde_json::Value = serde_json::from_str(&applied).unwrap();
        assert_eq!(report["literal"], true);
        assert_eq!(report["remaining"]["pages"], 0, "{report}");

        let db = rusqlite::Connection::open(root.join("data/db/memory.sqlite")).unwrap();
        let left: i64 = db
            .query_row(
                "SELECT (SELECT count(*) FROM pages WHERE body LIKE ?1) \
                      + (SELECT count(*) FROM audit_log WHERE detail LIKE ?1)",
                [format!("%{VALUE}%")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
        let log = std::fs::read_to_string(root.join("serve.log")).unwrap_or_default();
        assert!(!log.contains(VALUE), "the server log holds the value");
    }

    /// Whether the database file or its WAL holds `needle` anywhere: rows,
    /// free pages, FTS segments and frames alike.
    fn database_bytes_hold(root: &Path, needle: &str) -> bool {
        ["memory.sqlite", "memory.sqlite-wal"].iter().any(|name| {
            std::fs::read(root.join("data/db").join(name)).is_ok_and(|bytes| {
                bytes
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes())
            })
        })
    }

    /// Overwrite every column a redaction walks, in the rows this server has,
    /// so the list follows the schema instead of this test. Tables with no row
    /// here are planted one by one in the store suite.
    fn plant_in_every_walked_column(root: &Path) -> usize {
        let db = rusqlite::Connection::open(root.join("data/db/memory.sqlite")).unwrap();
        db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
        let mut planted = 0;
        for (table, column) in ai_memory_store::redact_covered_columns() {
            // Live pages are redacted from their file, planted with the CLI.
            let filter = if table == "pages" {
                "is_latest = 0"
            } else {
                "1"
            };
            let json = column.ends_with("_json")
                || matches!(
                    column,
                    "detail"
                        | "extension"
                        | "filters"
                        | "explanation"
                        | "applies_to"
                        | "open_questions"
                        | "next_steps"
                        | "files_touched"
                );
            let value = if json {
                format!("[\"{column} {CANARY}\"]")
            } else {
                format!("{column} {CANARY}")
            };
            planted += db
                .execute(
                    &format!("UPDATE {table} SET {column} = ?1 WHERE {filter}"),
                    [value],
                )
                .unwrap_or_else(|e| panic!("{table}.{column}: {e}"));
        }
        planted
    }

    /// The claim the command makes, checked on the bytes: after `--confirm`
    /// and a compaction, neither the database file nor the WAL holds the value
    /// anywhere. Without the compaction they still do, and the exit status
    /// says so on that run and on the next, which finds no row to rewrite.
    #[tokio::test]
    async fn no_byte_of_the_value_is_left_in_the_database_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("data")).unwrap();
        let client = reqwest::Client::new();
        {
            let (_server, base) = serve(&client, root).await;
            for version in ["v1", "v2"] {
                cli(
                    root,
                    &base,
                    &[
                        "write-page",
                        "--workspace",
                        "default",
                        "--project",
                        "redact-e2e",
                        "--path",
                        "notes/deploy.md",
                        "--body",
                        &format!("{version} uses {CANARY}"),
                    ],
                );
            }
            let hook = client
                .post(format!(
                    "{base}/hook?event=user-prompt-submit&agent=claude-code\
                     &workspace=default&project=redact-e2e"
                ))
                .json(&serde_json::json!({
                    "session_id": "6f1c7f0e-4c0e-4f0e-8f0e-000000000001",
                    "cwd": "/repo",
                    "prompt": format!("deploy with {CANARY}"),
                }))
                .send()
                .await
                .unwrap();
            assert!(hook.status().is_success(), "{hook:?}");
            let db = rusqlite::Connection::open(root.join("data/db/memory.sqlite")).unwrap();
            for _ in 0..200 {
                let landed: i64 = db
                    .query_row("SELECT count(*) FROM observations", [], |r| r.get(0))
                    .unwrap();
                if landed > 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        }
        assert!(
            plant_in_every_walked_column(root) >= 6,
            "control: rows were planted"
        );
        std::fs::write(
            root.join("data/config.toml"),
            "[sanitize]\nextra_patterns = [\"CANARY-[a-z]+-[0-9]+\"]\n",
        )
        .unwrap();
        let (_server, base) = serve(&client, root).await;
        let run = |args: &[&str]| {
            let (code, text) = redact(root, &base, None, args, None);
            assert!(!text.contains(CANARY), "{text}");
            let report: serde_json::Value = serde_json::from_str(&text).unwrap();
            (code, report)
        };
        let owes_compaction = |report: &serde_json::Value| {
            report["incomplete"]
                .as_array()
                .unwrap()
                .iter()
                .any(|reason| reason == "free_pages")
        };

        for attempt in ["the apply", "a rerun that finds nothing"] {
            let (code, report) = run(&["--rescrub", "--confirm", "--json"]);
            assert_eq!(report["remaining"]["rows"], 0, "{report}");
            assert_eq!(code, 3, "{attempt}: {report}");
            assert!(owes_compaction(&report), "{attempt}: {report}");
            assert!(
                database_bytes_hold(root, CANARY),
                "control: {attempt} left the old bytes in the file"
            );
        }

        let (_, report) = run(&["--rescrub", "--confirm", "--compact", "--json"]);
        assert!(report["compaction"].is_object(), "{report}");
        assert!(!owes_compaction(&report), "{report}");
        assert!(
            !database_bytes_hold(root, CANARY),
            "the compaction left the value in the database files: {report}"
        );
    }
}
