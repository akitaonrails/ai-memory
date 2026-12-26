//! `ai-memory redact --rescrub` through the shipped binary (#3279): a page is
//! written while the server's rules do not know the canary, the operator adds
//! an `[sanitize].extra_patterns` rule and restarts, and the command finds and
//! then removes every stored copy. This is the path an operator actually
//! takes, so it proves the configured sanitizer reaches the admin route and
//! that the CLI output never echoes the value.

/// Starts the server twice: seconds, so the slow tier.
mod slow {
    use std::path::Path;
    use std::process::Command;

    use crate::e2e_support::{ServerGuard, hermetic, run_cli, start_serve};

    const BIN: &str = env!("CARGO_BIN_EXE_ai-memory");
    const CANARY: &str = "CANARY-legacy-0123456789";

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

        let preview = cli(root, &base, &["redact", "--rescrub"]);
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

        let applied = cli(root, &base, &["redact", "--rescrub", "--confirm"]);
        assert!(!applied.contains(CANARY), "{applied}");
        let body = page(root, &base);
        assert!(
            !body.contains(CANARY) && body.contains("[REDACTED:custom]"),
            "{body}"
        );

        let again: serde_json::Value = serde_json::from_str(&cli(
            root,
            &base,
            &["redact", "--rescrub", "--confirm", "--json"],
        ))
        .unwrap();
        for table in again["tables"].as_array().unwrap() {
            assert_eq!(table["rows_redacted"], 0, "{again}");
        }
    }
}
