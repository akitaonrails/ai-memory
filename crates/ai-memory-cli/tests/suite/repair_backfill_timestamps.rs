//! Machine-readable reports when timestamp repair has no candidates to send.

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
