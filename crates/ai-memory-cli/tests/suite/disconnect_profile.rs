//! Execute only against a synthetic relocated profile, with no server config.

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn disconnect_profile_cli_confirms_digest_and_never_loads_server_configuration() {
    use std::process::Command;
    let temp = tempfile::tempdir().unwrap();
    let profile = temp.path().canonicalize().unwrap().join("profile");
    std::fs::create_dir(&profile).unwrap();
    std::fs::write(profile.join("settings.json"), r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"ai-memory hook --event stop --agent claude-code --server-url http://127.0.0.1:49374"}]}]},"credential_fixture":"SYNTHETIC_ONLY"}"#).unwrap();
    let invoke = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ai-memory"))
            .env_clear()
            .env("HOME", temp.path())
            .arg("--config")
            .arg(temp.path().join("nonexistent-server-config.toml"))
            .args([
                "disconnect-profile",
                "--agent",
                "claude-code",
                "--config-dir",
            ])
            .arg(&profile)
            .arg("--json")
            .args(extra)
            .output()
            .unwrap()
    };
    let preview = invoke(&[]);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(plan["schema_version"], 1);
    assert_eq!(plan["status"], "planned");
    assert!(!String::from_utf8_lossy(&preview.stdout).contains("SYNTHETIC_ONLY"));
    assert!(!profile.join(".ai-memory-disconnect.lock").exists());
    let missing_confirmation = invoke(&["--apply"]);
    assert!(!missing_confirmation.status.success());
    let stale = invoke(&["--apply", "--yes", "--expected-plan-digest", "incorrect"]);
    assert!(!stale.status.success());
    let refusal: serde_json::Value = serde_json::from_slice(&stale.stdout).unwrap();
    assert_eq!(refusal["status"], "rejected");
    let applied = invoke(&[
        "--apply",
        "--yes",
        "--expected-plan-digest",
        plan["plan_digest"].as_str().unwrap(),
    ]);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(result["status"], "applied");
    assert!(
        std::fs::read_to_string(profile.join("settings.json"))
            .unwrap()
            .contains("SYNTHETIC_ONLY")
    );
    let repeated: serde_json::Value = serde_json::from_slice(&invoke(&[]).stdout).unwrap();
    assert_eq!(repeated["status"], "noop");
    assert!(!temp.path().join(".config").exists());
    assert!(!temp.path().join(".local").exists());
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[test]
fn unsupported_platform_refuses_without_accessing_the_profile() {
    let temp = tempfile::tempdir().unwrap();
    let profile = temp.path().join("does-not-exist");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ai-memory"))
        .env("HOME", temp.path())
        .arg("--config")
        .arg(temp.path().join("does-not-exist.toml"))
        .args([
            "disconnect-profile",
            "--agent",
            "claude-code",
            "--config-dir",
        ])
        .arg(&profile)
        .arg("--json")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["status"], "rejected");
    assert_eq!(report["reason"], "unsupported-platform");
    assert!(!profile.exists());
}
