//! Real CLI exit status and output when the hook batch endpoint fails.
#![cfg(unix)]
use axum::{Json, Router, http::StatusCode, routing::post};
use serde_json::{Value, json};

#[tokio::test]
async fn replay_refuses_legacy_partial_and_terminal_drop_acknowledgements() {
    for ack in [
        json!({"accepted": 3}),
        json!({"accepted": 1, "accepted_indices": [0], "failed_index": 1,
               "results": [{"index": 0, "outcome": "stored"}]}),
        json!({"accepted": 3, "results": [
            {"index": 0, "outcome": "stored"},
            {"index": 1, "outcome": "dropped_collision"},
            {"index": 2, "outcome": "ignored_end"}
        ]}),
    ] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(project.path()).unwrap();
        let transcripts = home
            .path()
            .join(".claude/projects")
            .join(cwd.to_string_lossy().replace('/', "-"));
        std::fs::create_dir_all(&transcripts).unwrap();
        let sid = "11111111-2222-3333-4444-555555555555";
        crate::e2e_support::write_jsonl(
            &transcripts.join(format!("{sid}.jsonl")),
            &[
                json!({"sessionId": sid, "cwd": cwd}),
                json!({"type": "user", "message": {"role": "user", "content": [{"type":"text", "text":"fixture history"}]}}),
            ],
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let response = ack.clone();
        let app = Router::new().route(
            "/hook/batch",
            post(move || {
                let response = response.clone();
                async move { Json(response) }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let data = tempfile::tempdir().unwrap();
        let output = tokio::process::Command::from(crate::e2e_support::hermetic(env!(
            "CARGO_BIN_EXE_ai-memory"
        )))
        .current_dir(&cwd)
        .env("AI_MEMORY_HOME", home.path())
        .env("AI_MEMORY_DATA_DIR", data.path())
        .env("AI_MEMORY_SERVER_URL", format!("http://{addr}"))
        .args([
            "backfill",
            "--workspace",
            "review",
            "--project",
            "fixture",
            "--force",
        ])
        .output()
        .await
        .unwrap();
        assert!(!output.status.success(), "ack was accepted: {ack}");
        server.abort();
    }
}

#[tokio::test]
async fn import_failures_are_errors_in_human_json_and_quiet_modes() {
    for imported in 0..=2_usize {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(project.path()).unwrap();
        let transcripts = home
            .path()
            .join(".claude/projects")
            .join(cwd.to_string_lossy().replace('/', "-"));
        std::fs::create_dir_all(&transcripts).unwrap();
        for sid in [
            "11111111-2222-3333-4444-555555555555",
            "99999999-2222-3333-4444-555555555555",
        ] {
            crate::e2e_support::write_jsonl(
                &transcripts.join(format!("{sid}.jsonl")),
                &[
                    json!({"sessionId": sid, "cwd": cwd}),
                    json!({"type": "user", "message": {"role": "user", "content": [{"type":"text", "text":"fixture history"}]}}),
                ],
            );
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/hook/batch",
            post(move |Json(items): Json<Vec<Value>>| async move {
                if imported == 2
                    || (imported == 1 && items[0]["url"].as_str().unwrap().contains("99999999"))
                {
                    let results = (0..items.len())
                        .map(|index| json!({"index": index, "outcome": "stored"}))
                        .collect::<Vec<_>>();
                    (
                        StatusCode::OK,
                        Json(json!({"accepted": items.len(), "results": results})),
                    )
                } else {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": "injected batch failure"})),
                    )
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for mode in ["human", "json", "quiet", "closed", "closed-json"] {
            let data = tempfile::tempdir().unwrap();
            let mut cmd = crate::e2e_support::hermetic(env!("CARGO_BIN_EXE_ai-memory"));
            cmd.current_dir(&cwd)
                .env("AI_MEMORY_HOME", home.path())
                .env("AI_MEMORY_DATA_DIR", data.path())
                .env("AI_MEMORY_SERVER_URL", format!("http://{addr}"))
                .args([
                    "backfill",
                    "--workspace",
                    "review",
                    "--project",
                    "fixture",
                    "--force",
                ]);
            if matches!(mode, "json" | "closed-json") {
                cmd.arg("--json");
            }
            if mode == "quiet" {
                cmd.args(["--auto", "--quiet"]);
            }
            let mut command = tokio::process::Command::from(cmd);
            let output = if mode.starts_with("closed") {
                // Close before spawning so the report always hits a broken pipe.
                let (read, write) = std::io::pipe().unwrap();
                drop(read);
                command
                    .stdout(std::process::Stdio::from(write))
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
                    .wait_with_output()
                    .await
                    .unwrap()
            } else {
                command.output().await.unwrap()
            };
            let stdout = String::from_utf8(output.stdout).unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(
                output.status.code(),
                Some(i32::from(imported < 2)),
                "{mode}, imported={imported}: {stdout} {stderr}"
            );
            if imported < 2 {
                assert!(
                    stderr.contains("injected batch failure"),
                    "failure detail lost: {stderr}"
                );
                assert!(stderr.contains("failed to import"), "{stderr}");
            }
            if mode == "json" {
                let report: Value = serde_json::from_str(&stdout).unwrap();
                assert_eq!(report["selected"], 2);
                assert_eq!(report["imported_sessions"], imported);
                assert_eq!(report["failed_sessions"], 2 - imported);
            } else if mode == "quiet" || mode.starts_with("closed") {
                assert!(stdout.is_empty());
            } else if imported < 2 {
                assert!(
                    stdout.contains("failed"),
                    "human summary must include failures: {stdout}"
                );
            }
        }
        server.abort();
    }
}
