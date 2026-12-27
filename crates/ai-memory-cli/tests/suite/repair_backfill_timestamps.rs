//! Machine-readable reports for timestamp repair.

#[test]
fn empty_json_report_is_an_array_in_preview_and_apply_modes() {
    let root = tempfile::tempdir().unwrap();
    for confirm in [false, true] {
        let mut cmd = crate::e2e_support::hermetic(env!("CARGO_BIN_EXE_ai-memory"));
        cmd.current_dir(root.path())
            .env("AI_MEMORY_HOME", root.path())
            .env("AI_MEMORY_DATA_DIR", root.path().join("data"))
            .env("AI_MEMORY_SERVER_URL", "http://127.0.0.1:1")
            .args([
                "repair-backfill-timestamps",
                "--workspace",
                "ws",
                "--project",
                "proj",
                "--json",
            ]);
        if confirm {
            cmd.arg("--confirm");
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report, serde_json::json!([]));
    }
}

mod slow {
    use crate::e2e_support::{hermetic, start_serve, write_jsonl};
    use serde_json::{Value, json};

    #[tokio::test]
    async fn repair_reads_the_same_qwen_store_as_backfill() {
        let tmp = tempfile::tempdir().unwrap();
        // Match the child process's cwd spelling. Resolve symlinks on Unix,
        // but avoid the verbatim prefix canonicalize() adds on Windows.
        let home = if cfg!(windows) {
            tmp.path().to_path_buf()
        } else {
            tmp.path().canonicalize().unwrap()
        };
        let cwd = home.join("repo");
        std::fs::create_dir(&cwd).unwrap();
        let id = "129fb520-b2ec-4e15-abf0-5f066da4c94b";
        // A stale copy under the default root would make a healthy session
        // look flattened and eligible for a timestamp rewrite.
        for (store, year) in [(".qwen", 2021), ("runtime", 2024)] {
            let chats = home.join(store).join("projects/fixture/chats");
            std::fs::create_dir_all(&chats).unwrap();
            write_jsonl(
                &chats.join(format!("{id}.jsonl")),
                &[json!({
                    "uuid": "u1", "parentUuid": null, "sessionId": id, "cwd": cwd,
                    "timestamp": format!("{year}-01-05T00:00:00Z"), "type": "user",
                    "message": {"role": "user", "parts": [{"text": "hello"}]}
                })],
            );
        }
        std::fs::write(
            home.join(".qwen/settings.json"),
            r#"{"advanced":{"runtimeOutputDir":"~/runtime"}}"#,
        )
        .unwrap();
        let command = |name: &str| {
            let mut cmd = hermetic(env!("CARGO_BIN_EXE_ai-memory"));
            cmd.current_dir(&cwd)
                .env("AI_MEMORY_HOME", &home)
                .env("AI_MEMORY_DATA_DIR", home.join("data"))
                .env("AI_MEMORY_EMBEDDING_PROVIDER", "none")
                .env_remove("QWEN_RUNTIME_DIR")
                .env_remove("QWEN_HOME")
                .env("QWEN_CODE_SYSTEM_SETTINGS_PATH", home.join("missing.json"))
                .env("QWEN_CODE_SYSTEM_DEFAULTS_PATH", home.join("missing.json"))
                .args([name, "--workspace", "ws", "--project", "proj"]);
            cmd
        };
        let (_server, base) =
            start_serve(&reqwest::Client::new(), &home.join("serve.log"), |port| {
                let mut cmd = command("serve");
                cmd.args([
                    "--transport",
                    "http",
                    "--bind",
                    &format!("127.0.0.1:{port}"),
                    "--no-watcher",
                ]);
                cmd
            })
            .await;
        let report = |name: &str| -> Value {
            let out = command(name)
                .env("AI_MEMORY_SERVER_URL", &base)
                .arg("--json")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            serde_json::from_slice(&out.stdout).unwrap()
        };
        let imported = report("backfill");
        assert_eq!(imported["imported_events"], 1, "{imported}");
        let preview = report("repair-backfill-timestamps");
        assert_eq!(preview[0]["repaired"], json!([]), "{preview}");
        assert_eq!(
            preview[0]["skipped"],
            json!([{"session_id": id, "reason": "unchanged"}])
        );
    }
}
