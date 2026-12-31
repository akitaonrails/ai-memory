//! Integration tests for `ai-memory backup-agents` and `ai-memory restore-agents`.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use ai_memory_core::lower_hex;

static CLI_TEST_LOCK: Mutex<()> = Mutex::new(());

fn cli_test_lock() -> MutexGuard<'static, ()> {
    CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ai-memory")
}

fn command_with_env(home: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(bin());
    let config_home = home.join(".config");
    let data_home = home.join(".local/share");
    for dir in [&config_home, &data_home] {
        fs::create_dir_all(dir).unwrap();
    }
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", config_home)
        .env("XDG_DATA_HOME", data_home)
        .env("AI_MEMORY_HOME", home)
        .env("AI_MEMORY_DATA_DIR", home.join(".ai-memory-data"))
        .env("AI_MEMORY_EMBEDDING_PROVIDER", "none")
        .env_remove("AI_MEMORY_SERVER_URL")
        .env_remove("AI_MEMORY_AUTH_TOKEN")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env_remove("COPILOT_HOME")
        .env_remove("GEMINI_CLI_HOME")
        .env_remove("GROK_HOME")
        .env_remove("HERMES_HOME")
        .env_remove("HERMES_DATA_DIR_SUFFIX")
        .env_remove("JUNIE_HOME")
        .env_remove("KIMI_CODE_HOME")
        .env_remove("KIRO_HOME")
        .env_remove("QWEN_HOME")
        .env_remove("MINIMAX_DATA_DIR");
    #[cfg(windows)]
    command
        .env("APPDATA", home.join("AppData/Roaming"))
        .env("LOCALAPPDATA", home.join("AppData/Local"));
    command
}

#[test]
fn empty_agent_backup_reports_reserved_status_only_when_requested() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let destination = home.path().join("agents.tar.gz");
    let status_env = "AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS";
    let run_backup = |wrapper_status, dry_run| {
        let mut command = command_with_env(home.path(), project.path());
        command
            .args([
                "--language",
                "en",
                "backup-agents",
                "--agents",
                "claude",
                "--scope",
                "project",
                "--to",
            ])
            .arg(&destination)
            .env_remove(status_env);
        if wrapper_status {
            command.env(status_env, "1");
        }
        if dry_run {
            command.arg("--dry-run");
        }
        command.output().unwrap()
    };

    assert!(run_backup(false, false).status.success());
    let empty = run_backup(true, false);
    assert_eq!(empty.status.code(), Some(42));
    assert!(String::from_utf8_lossy(&empty.stdout).contains("No AI agent assets detected"));
    assert!(run_backup(true, true).status.success());
    assert!(!destination.exists());

    fs::write(&destination, b"previous archive bytes").unwrap();
    assert_eq!(run_backup(true, false).status.code(), Some(42));
    assert_eq!(fs::read(&destination).unwrap(), b"previous archive bytes");

    fs::write(project.path().join("CLAUDE.md"), "# Test instructions").unwrap();
    let written = run_backup(true, false);
    assert!(written.status.success(), "{written:?}");
    assert!(fs::read(&destination).unwrap().starts_with(&[0x1f, 0x8b]));
}

#[test]
fn closed_report_pipe_preserves_agent_backup_status() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let dest = home.path().join("agents.tar.gz");
    let backup = |dry_run| {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut cmd = command_with_env(home.path(), project.path());
        cmd.args([
            "backup-agents",
            "--agents",
            "claude",
            "--scope",
            "project",
            "--to",
        ])
        .arg(&dest)
        .env("AI_MEMORY_WRAPPER_EMPTY_BACKUP_STATUS", "1")
        .stdout(writer);
        if dry_run {
            cmd.arg("--dry-run");
        }
        cmd.output().unwrap()
    };
    assert_eq!(backup(false).status.code(), Some(42));
    fs::write(project.path().join("CLAUDE.md"), "# Test instructions").unwrap();
    assert!(backup(true).status.success());
    assert!(!dest.exists());
    assert!(backup(false).status.success());
    assert!(fs::read(dest).unwrap().starts_with(&[0x1f, 0x8b]));
}

// Sparse files keep this cheap: the selection is refused from metadata
// before any asset is read, so the 525 MiB are never touched.
#[cfg(unix)]
#[test]
fn oversized_agent_backup_keeps_the_previous_archive() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let destination = home.path().join("agents.tar.gz");
    let backup = || {
        command_with_env(home.path(), project.path())
            .args([
                "--language",
                "en",
                "backup-agents",
                "--agents",
                "claude",
                "--scope",
                "project",
                "--to",
            ])
            .arg(&destination)
            .output()
            .unwrap()
    };

    fs::write(project.path().join("CLAUDE.md"), "# Test instructions").unwrap();
    assert!(backup().status.success());
    let previous_archive = fs::read(&destination).unwrap();

    let skills = project.path().join(".claude/skills/example");
    fs::create_dir_all(&skills).unwrap();
    // Each sparse file fits the per-asset limit, but the payload as a
    // whole exceeds the restore limit even though gzip makes it small.
    for index in 0..5 {
        fs::File::create(skills.join(format!("resource-{index}.bin")))
            .unwrap()
            .set_len(105 * 1024 * 1024)
            .unwrap();
    }

    let rejected = backup();
    assert!(!rejected.status.success(), "{rejected:?}");
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("restore payload limit"));
    assert!(!String::from_utf8_lossy(&rejected.stdout).contains("Backed up"));
    assert_eq!(fs::read(&destination).unwrap(), previous_archive);
}

fn claude_desktop_config_in(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home.join("Library/Application Support/Claude/claude_desktop_config.json")
    }
    #[cfg(target_os = "windows")]
    {
        home.join("AppData/Roaming/Claude/claude_desktop_config.json")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        // `command_with_env` points XDG_CONFIG_HOME at `home/.config`.
        home.join(".config/Claude/claude_desktop_config.json")
    }
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    lower_hex(Sha256::digest(bytes))
}

fn write_agent_archive(path: &Path, entries: serde_json::Value, bodies: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    let manifest = serde_json::to_vec(&serde_json::json!({
        "version": 1,
        "created_at": "2026-09-28T00:00:00Z",
        "host": { "os": "linux", "arch": "x86_64" },
        "sanitized": false,
        "entries": entries,
    }))
    .unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_size(manifest.len() as u64);
    header.set_mode(0o600);
    header.set_cksum();
    archive
        .append_data(&mut header, "manifest.json", manifest.as_slice())
        .unwrap();
    for (name, body) in bodies {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        archive.append_data(&mut header, name, *body).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap();
}

#[test]
fn backup_and_restore_agents_round_trip() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    // 1. Setup mock agent assets
    // Claude
    let claude_settings = home.path().join(".claude/settings.json");
    fs::create_dir_all(claude_settings.parent().unwrap()).unwrap();
    fs::write(
        &claude_settings,
        r#"{"mcpServers":{"local":{"command":"test"}}}"#,
    )
    .unwrap();

    let claude_skill = home.path().join(".claude/skills/test-skill/SKILL.md");
    fs::create_dir_all(claude_skill.parent().unwrap()).unwrap();
    fs::write(&claude_skill, "# Claude Skill\nDetails here").unwrap();

    let claude_md = project.path().join("CLAUDE.md");
    fs::write(&claude_md, "# Project Instructions\nClaude rules").unwrap();

    // Codex
    let codex_config = home.path().join(".codex/config.toml");
    fs::create_dir_all(codex_config.parent().unwrap()).unwrap();
    fs::write(
        &codex_config,
        "[mcp_servers.demo]\nurl = \"http://localhost\"\n",
    )
    .unwrap();

    let codex_hooks = home.path().join(".codex/hooks.json");
    let hooks =
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo ready"}]}]}}"#;
    fs::write(codex_hooks, hooks).unwrap();

    let agents_md = project.path().join("AGENTS.md");
    fs::write(&agents_md, "# Project Rules\nCodex rules").unwrap();
    let shared_skill = project.path().join(".agents/skills/shared/SKILL.md");
    fs::create_dir_all(shared_skill.parent().unwrap()).unwrap();
    fs::write(&shared_skill, "# Shared skill").unwrap();

    let opencode_config = home.path().join(".config/opencode/opencode.json");
    fs::create_dir_all(opencode_config.parent().unwrap()).unwrap();
    fs::write(&opencode_config, r#"{"mcp":{}}"#).unwrap();

    let desktop_config = claude_desktop_config_in(home.path());
    fs::create_dir_all(desktop_config.parent().unwrap()).unwrap();
    fs::write(&desktop_config, r#"{"mcpServers":{"desktop":{}}}"#).unwrap();

    // Antigravity / Gemini
    let agy_mcp = home.path().join(".gemini/config/mcp_config.json");
    fs::create_dir_all(agy_mcp.parent().unwrap()).unwrap();
    fs::write(
        &agy_mcp,
        r#"{"mcpServers":{"agy":{"url":"http://127.0.0.1"}}}"#,
    )
    .unwrap();

    let backup_tar = project.path().join("backup.tar.gz");
    fs::write(&backup_tar, "previous archive").unwrap();

    // 2. Run backup-agents
    let output = command_with_env(home.path(), project.path())
        .args([
            "backup-agents",
            "-o",
            backup_tar.to_str().unwrap(),
            "--include-secrets",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "backup-agents failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&backup_tar).unwrap().permissions().mode() & 0o777,
            0o600,
            "archives containing secrets must be private before writing"
        );
    }
    assert!(backup_tar.exists(), "backup tarball was not created");

    // 3. Restore into clean sandbox
    let restore_home = tempfile::tempdir().unwrap();
    let restore_project = tempfile::tempdir().unwrap();

    // Dry-run first
    let dry_run = command_with_env(restore_home.path(), restore_project.path())
        .args(["restore-agents", "-i", backup_tar.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(dry_run.status.success());
    let dry_stdout = String::from_utf8_lossy(&dry_run.stdout);
    assert!(dry_stdout.contains("[CREATE]"));
    assert!(!restore_home.path().join(".claude/settings.json").exists());

    // Apply restore
    let restore = command_with_env(restore_home.path(), restore_project.path())
        .args([
            "restore-agents",
            "-i",
            backup_tar.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore-agents failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );

    // Verify restored assets
    let restored_claude =
        fs::read_to_string(restore_home.path().join(".claude/settings.json")).unwrap();
    assert_eq!(
        restored_claude,
        r#"{"mcpServers":{"local":{"command":"test"}}}"#
    );

    let restored_skill = fs::read_to_string(
        restore_home
            .path()
            .join(".claude/skills/test-skill/SKILL.md"),
    )
    .unwrap();
    assert_eq!(restored_skill, "# Claude Skill\nDetails here");

    let restored_claude_md = fs::read_to_string(restore_project.path().join("CLAUDE.md")).unwrap();
    assert_eq!(restored_claude_md, "# Project Instructions\nClaude rules");

    let restored_codex =
        fs::read_to_string(restore_home.path().join(".codex/config.toml")).unwrap();
    assert_eq!(
        restored_codex,
        "[mcp_servers.demo]\nurl = \"http://localhost\"\n"
    );
    assert_eq!(
        fs::read_to_string(restore_home.path().join(".codex/hooks.json")).unwrap(),
        hooks
    );

    let restored_agents_md = fs::read_to_string(restore_project.path().join("AGENTS.md")).unwrap();
    assert_eq!(restored_agents_md, "# Project Rules\nCodex rules");
    assert_eq!(
        fs::read_to_string(
            restore_project
                .path()
                .join(".agents/skills/shared/SKILL.md")
        )
        .unwrap(),
        "# Shared skill"
    );

    let restored_agy =
        fs::read_to_string(restore_home.path().join(".gemini/config/mcp_config.json")).unwrap();
    assert_eq!(
        restored_agy,
        r#"{"mcpServers":{"agy":{"url":"http://127.0.0.1"}}}"#
    );
    assert!(
        restore_home
            .path()
            .join(".config/opencode/opencode.json")
            .exists()
    );
    assert_eq!(
        fs::read_to_string(claude_desktop_config_in(restore_home.path())).unwrap(),
        r#"{"mcpServers":{"desktop":{}}}"#
    );
}

#[test]
fn antigravity_backup_round_trips_every_documented_skill_root() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let fixtures = [
        (
            home.path().join(".gemini/config/skills/app/SKILL.md"),
            "# App and IDE skill",
        ),
        (
            home.path()
                .join(".gemini/antigravity-cli/skills/cli/SKILL.md"),
            "# CLI skill",
        ),
        (
            project.path().join(".agents/skills/workspace/SKILL.md"),
            "# Workspace skill",
        ),
    ];
    for (path, body) in &fixtures {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let obsolete = project.path().join(".gemini/skills/obsolete/SKILL.md");
    fs::create_dir_all(obsolete.parent().unwrap()).unwrap();
    fs::write(&obsolete, "# Old undocumented root").unwrap();

    let archive = project.path().join("antigravity.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args([
            "backup-agents",
            "-o",
            archive.to_str().unwrap(),
            "--agents",
            "antigravity",
            "--include-secrets",
        ])
        .output()
        .unwrap();
    assert!(
        backup.status.success(),
        "backup failed: {}",
        String::from_utf8_lossy(&backup.stderr)
    );

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .args([
            "restore-agents",
            "-i",
            archive.to_str().unwrap(),
            "--agents",
            "antigravity",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );
    assert_eq!(
        fs::read_to_string(
            restored_home
                .path()
                .join(".gemini/config/skills/app/SKILL.md")
        )
        .unwrap(),
        "# App and IDE skill"
    );
    assert_eq!(
        fs::read_to_string(
            restored_home
                .path()
                .join(".gemini/antigravity-cli/skills/cli/SKILL.md")
        )
        .unwrap(),
        "# CLI skill"
    );
    assert_eq!(
        fs::read_to_string(
            restored_project
                .path()
                .join(".agents/skills/workspace/SKILL.md")
        )
        .unwrap(),
        "# Workspace skill"
    );
    assert!(
        !restored_project
            .path()
            .join(".gemini/skills/obsolete/SKILL.md")
            .exists(),
        "the undocumented legacy project path must not be archived"
    );
}

fn backup_agents_args(archive: &Path, agent: &str) -> Vec<String> {
    vec![
        "backup-agents".to_string(),
        "-o".to_string(),
        archive.display().to_string(),
        "--agents".to_string(),
        agent.to_string(),
    ]
}

fn restore_agents_args(archive: &Path, agent: &str) -> Vec<String> {
    vec![
        "restore-agents".to_string(),
        "-i".to_string(),
        archive.display().to_string(),
        "--agents".to_string(),
        agent.to_string(),
        "--apply".to_string(),
    ]
}

fn assert_success(output: &std::process::Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// Match the child's physical working directory on macOS (/private/var),
// without introducing a verbatim path prefix on Windows.
fn working_dir_path(dir: &Path) -> PathBuf {
    if cfg!(unix) {
        dir.canonicalize().unwrap()
    } else {
        dir.to_path_buf()
    }
}

#[test]
fn backup_agents_archives_a_shared_home_skill_once() {
    let _guard = cli_test_lock();
    let temp = tempfile::tempdir().unwrap();
    let home = working_dir_path(temp.path());
    let skill = home.join(".agents/skills/demo/SKILL.md");
    let rules = home.join("AGENTS.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    for agents in ["codex", "qwen,antigravity"] {
        // Antigravity discovers the project skill before Qwen finds the global one.
        fs::write(&skill, "# Shared").unwrap();
        fs::write(&rules, "# Project only").unwrap();
        let archive = home.join("backup.tar.gz");
        let backup = command_with_env(&home, &home)
            .args(backup_agents_args(&archive, agents))
            .output()
            .unwrap();
        assert_success(&backup, agents);
        fs::remove_file(&skill).unwrap();
        fs::remove_file(&rules).unwrap();
        let restore = command_with_env(&home, &home)
            .args(restore_agents_args(&archive, agents))
            .output()
            .unwrap();
        assert_success(&restore, agents);
        assert_eq!(fs::read_to_string(&skill).unwrap(), "# Shared");
        assert_eq!(fs::read_to_string(&rules).unwrap(), "# Project only");
        let entries = read_archive_entries_bytes(&archive);
        assert!(
            !entries
                .iter()
                .any(|(path, _)| path.starts_with("project/") && path.ends_with("SKILL.md"))
        );
    }
}

#[test]
fn backup_agents_preserves_separate_skills_with_the_same_relative_path() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let path = ".agents/skills/demo/SKILL.md";
    for (root, text) in [(home.path(), "# Global"), (project.path(), "# Project")] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    let archive = home.path().join("backup.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args(backup_agents_args(&archive, "codex"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");
    let dest = tempfile::tempdir().unwrap();
    let shared = working_dir_path(dest.path());
    let conflict = command_with_env(&shared, &shared)
        .args(restore_agents_args(&archive, "codex"))
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("more than one asset"));
    assert!(!shared.join(path).exists());
    let separate = tempfile::tempdir().unwrap();
    let restore = command_with_env(&shared, separate.path())
        .args(restore_agents_args(&archive, "codex"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");
    assert_eq!(fs::read_to_string(shared.join(path)).unwrap(), "# Global");
    assert_eq!(
        fs::read_to_string(separate.path().join(path)).unwrap(),
        "# Project"
    );
}

#[test]
fn claude_mcp_follows_claude_config_dir_on_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let active = home.path().join("active profile");
    fs::create_dir(&active).unwrap();
    let mcp = r#"{"mcpServers":{"active":{}}}"#;
    let inactive = r#"{"mcpServers":{"inactive":{}}}"#;
    fs::write(active.join(".claude.json"), mcp).unwrap();
    fs::write(home.path().join(".claude.json"), inactive).unwrap();

    let archive = project.path().join("active.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .env("CLAUDE_CONFIG_DIR", &active)
        .args(backup_agents_args(&archive, "claude"))
        .output()
        .unwrap();
    assert_success(&backup, "backup relocated profile");
    let restored = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored.path(), project.path())
        .args(restore_agents_args(&archive, "claude"))
        .output()
        .unwrap();
    assert_success(&restore, "restore into default home");
    assert_eq!(
        fs::read_to_string(restored.path().join(".claude.json")).unwrap(),
        mcp
    );

    // A default-home archive has the same .claude.json entry as older backups.
    let archive = project.path().join("default.tar.gz");
    let backup = command_with_env(restored.path(), project.path())
        .args(backup_agents_args(&archive, "claude"))
        .output()
        .unwrap();
    assert_success(&backup, "backup default home");
    let destination = home.path().join("destination profile");
    fs::create_dir(&destination).unwrap();
    let target = destination.join(".claude.json");
    fs::write(&target, inactive).unwrap();
    let mut restore = command_with_env(home.path(), project.path());
    restore
        .env("CLAUDE_CONFIG_DIR", &destination)
        .args(restore_agents_args(&archive, "claude"));
    assert_success(&restore.output().unwrap(), "skip existing MCP config");
    assert_eq!(fs::read_to_string(&target).unwrap(), inactive);
    assert_success(
        &restore.arg("--force").output().unwrap(),
        "replace relocated MCP config",
    );
    assert_eq!(fs::read_to_string(target).unwrap(), mcp);
    assert_eq!(
        fs::read_to_string(home.path().join(".claude.json")).unwrap(),
        inactive
    );
}

/// `$CLAUDE_CONFIG_DIR/.claude.json` is a new read and write location: a
/// symlink there is neither archived on backup nor written through on
/// restore, with or without `--force`.
/// `claude_mcp_follows_claude_config_dir_on_backup_and_restore` is the
/// regular-file control.
#[cfg(unix)]
#[test]
fn claude_config_dir_mcp_symlinks_are_not_followed() {
    use std::os::unix::fs::symlink;

    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.json");
    let secret_body = r#"{"token":"must-not-leak"}"#;
    fs::write(&secret, secret_body).unwrap();
    let profile = home.path().join("profile");
    fs::create_dir(&profile).unwrap();
    symlink(&secret, profile.join(".claude.json")).unwrap();

    let archive = project.path().join("linked.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .env("CLAUDE_CONFIG_DIR", &profile)
        .args(backup_agents_args(&archive, "claude"))
        .output()
        .unwrap();
    assert_success(&backup, "backup linked profile");
    assert!(
        !archive.exists(),
        "a symlinked .claude.json must not be archived"
    );

    let source = tempfile::tempdir().unwrap();
    fs::write(source.path().join(".claude.json"), r#"{"mcpServers":{}}"#).unwrap();
    let archive = project.path().join("plain.tar.gz");
    let backup = command_with_env(source.path(), project.path())
        .args(backup_agents_args(&archive, "claude"))
        .output()
        .unwrap();
    assert_success(&backup, "backup default home");
    for force in [false, true] {
        let mut restore = command_with_env(home.path(), project.path());
        restore
            .env("CLAUDE_CONFIG_DIR", &profile)
            .args(restore_agents_args(&archive, "claude"));
        if force {
            restore.arg("--force");
        }
        let output = restore.output().unwrap();
        assert!(!output.status.success(), "force={force}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("symlinked path"),
            "force={force}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(&secret).unwrap(), secret_body);
        assert!(
            fs::symlink_metadata(profile.join(".claude.json"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}

#[test]
fn codex_assets_follow_codex_home_on_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let codex_home = home.path().join("active Codex home");
    let fixtures = [
        (
            "config.toml",
            "[mcp_servers.demo]\nurl = \"http://localhost\"\n",
        ),
        ("mcp.json", r#"{"mcpServers":{}}"#),
        ("skills/personal/SKILL.md", "# Personal Codex skill"),
        (
            "plugins/local/.codex-plugin/plugin.json",
            r#"{"name":"local"}"#,
        ),
    ];
    for (relative, body) in fixtures {
        let path = codex_home.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    let fake_token = "ghp_FAKE0123456789ABCDEFGHIJKLMNOPQRSTUV";
    let hooks = serde_json::json!({"hooks":{"SessionStart":[{"hooks":[{
        "type":"command",
        "command": format!("echo {fake_token}")
    }]}]}});
    fs::write(codex_home.join("hooks.json"), hooks.to_string()).unwrap();
    let shared_skill = home.path().join(".agents/skills/shared/SKILL.md");
    fs::create_dir_all(shared_skill.parent().unwrap()).unwrap();
    fs::write(shared_skill, "# Shared skill").unwrap();
    let inactive_skill = home.path().join(".codex/skills/stale/SKILL.md");
    fs::create_dir_all(inactive_skill.parent().unwrap()).unwrap();
    fs::write(inactive_skill, "# Stale skill").unwrap();

    let archive = project.path().join("codex-home.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .env("CODEX_HOME", &codex_home)
        .args(backup_agents_args(&archive, "codex"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let destination = restored_home.path().join("destination Codex home");
    let restore = command_with_env(restored_home.path(), project.path())
        .env("CODEX_HOME", &destination)
        .args(restore_agents_args(&archive, "codex"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");

    for (relative, body) in fixtures {
        assert_eq!(
            fs::read_to_string(destination.join(relative)).unwrap(),
            body
        );
    }
    let restored_hooks = fs::read_to_string(destination.join("hooks.json")).unwrap();
    assert!(!restored_hooks.contains(fake_token));
    assert!(restored_hooks.contains("[REDACTED:"));
    assert!(serde_json::from_str::<serde_json::Value>(&restored_hooks).is_ok());
    assert_eq!(
        fs::read_to_string(restored_home.path().join(".agents/skills/shared/SKILL.md")).unwrap(),
        "# Shared skill"
    );
    assert!(!restored_home.path().join(".codex").exists());
    assert!(!destination.join("skills/stale").exists());
}

#[test]
fn gemini_assets_follow_gemini_cli_home_on_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let gemini_home = home.path().join("active Gemini home");
    let settings = ".gemini/settings.json";
    let skill = ".gemini/skills/example/SKILL.md";
    let active_settings = r#"{"ui":{"theme":"Active profile"}}"#;
    let stale_settings = r#"{"ui":{"theme":"Default profile"}}"#;
    for (path, body) in [
        (gemini_home.join(settings), active_settings),
        (gemini_home.join(skill), "# Example Gemini skill"),
        (home.path().join(settings), stale_settings),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    let archive = project.path().join("gemini-home.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .env("GEMINI_CLI_HOME", &gemini_home)
        .args(backup_agents_args(&archive, "gemini"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let destination = restored_home.path().join("destination Gemini home");
    let restore = command_with_env(restored_home.path(), project.path())
        .env("GEMINI_CLI_HOME", &destination)
        .args(restore_agents_args(&archive, "gemini"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");
    assert_eq!(
        fs::read_to_string(destination.join(settings)).unwrap(),
        active_settings
    );
    assert_eq!(
        fs::read_to_string(destination.join(skill)).unwrap(),
        "# Example Gemini skill"
    );
    assert!(!restored_home.path().join(".gemini").exists());
}

/// `install-hooks` and `install-mcp` write Qwen Code's settings under
/// `QWEN_HOME`, so backup reads them there and restore puts them back there.
#[test]
fn qwen_assets_follow_qwen_home_on_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let qwen_home = home.path().join("active Qwen home");
    let fixtures = [
        ("settings.json", r#"{"mcpServers":{}}"#),
        ("skills/example/SKILL.md", "# Example Qwen skill"),
    ];
    for (relative, body) in fixtures {
        let path = qwen_home.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let stale = home.path().join(".qwen/skills/stale/SKILL.md");
    fs::create_dir_all(stale.parent().unwrap()).unwrap();
    fs::write(stale, "# Stale skill").unwrap();

    let archive = project.path().join("qwen-home.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .env("QWEN_HOME", &qwen_home)
        .args(backup_agents_args(&archive, "qwen-code"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let destination = restored_home.path().join("destination Qwen home");
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .env("QWEN_HOME", &destination)
        .args(restore_agents_args(&archive, "qwen-code"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");

    for (relative, body) in fixtures {
        assert_eq!(
            fs::read_to_string(destination.join(relative)).unwrap(),
            body
        );
    }
    assert!(!restored_home.path().join(".qwen").exists());
    assert!(!destination.join("skills/stale").exists());
}

#[test]
fn grok_assets_follow_grok_home_on_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let grok_home = home.path().join("active Grok home");
    let fixtures = [
        ("config.toml", "model = \"grok-code\"\n"),
        ("skills/example/SKILL.md", "# Example Grok skill"),
    ];
    for (relative, body) in fixtures {
        let path = grok_home.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let inactive_skill = home.path().join(".grok/skills/stale/SKILL.md");
    fs::create_dir_all(inactive_skill.parent().unwrap()).unwrap();
    fs::write(inactive_skill, "# Stale skill").unwrap();
    let project_config = "model = \"grok-project\"\n";
    let project_config_path = project.path().join(".grok/config.toml");
    fs::create_dir_all(project_config_path.parent().unwrap()).unwrap();
    fs::write(&project_config_path, project_config).unwrap();

    let archive = project.path().join("grok-home.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .env("GROK_HOME", &grok_home)
        .args(backup_agents_args(&archive, "grok"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let destination = restored_home.path().join("destination Grok home");
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .env("GROK_HOME", &destination)
        .args(restore_agents_args(&archive, "grok"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");

    for (relative, body) in fixtures {
        assert_eq!(
            fs::read_to_string(destination.join(relative)).unwrap(),
            body
        );
    }
    assert_eq!(
        fs::read_to_string(restored_project.path().join(".grok/config.toml")).unwrap(),
        project_config,
        "a project-scoped Grok config stays under the project"
    );
    assert!(!restored_home.path().join(".grok").exists());
    assert!(!destination.join("skills/stale").exists());
}

#[test]
fn kiro_cli_assets_follow_kiro_home_on_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let kiro_home = home.path().join("active Kiro home");
    let fixtures = [
        ("settings/mcp.json", r#"{"mcpServers":{}}"#),
        ("agents/example.json", r#"{"name":"example"}"#),
    ];
    for (relative, body) in fixtures {
        let path = kiro_home.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let inactive_agent = home.path().join(".kiro/agents/stale.json");
    fs::create_dir_all(inactive_agent.parent().unwrap()).unwrap();
    fs::write(inactive_agent, r#"{"name":"stale"}"#).unwrap();

    let archive = project.path().join("kiro-home.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .env("KIRO_HOME", &kiro_home)
        .args(backup_agents_args(&archive, "kiro-cli"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let destination = restored_home.path().join("destination Kiro home");
    let restore = command_with_env(restored_home.path(), project.path())
        .env("KIRO_HOME", &destination)
        .args(restore_agents_args(&archive, "kiro-cli"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");

    for (relative, body) in fixtures {
        assert_eq!(
            fs::read_to_string(destination.join(relative)).unwrap(),
            body
        );
    }
    assert!(!restored_home.path().join(".kiro").exists());
    assert!(!destination.join("agents/stale.json").exists());
}

/// Devin reads its user config from `%APPDATA%\devin` on Windows
/// (<https://docs.devin.ai/cli/reference/configuration/global-vs-local>), where
/// `install-mcp`, `install-hooks` and `install-skills` write it.
#[cfg(windows)]
#[test]
fn devin_assets_follow_appdata_on_windows_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    // `command_with_env` points APPDATA at home/AppData/Roaming.
    let devin = home.path().join("AppData/Roaming/devin");
    let fixtures = [
        ("config.json", r#"{"hooks":{}}"#),
        ("mcp_config.json", r#"{"mcpServers":{}}"#),
        ("skills/example/SKILL.md", "# Example Devin skill"),
    ];
    for (relative, body) in fixtures {
        let path = devin.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let inactive_skill = home.path().join(".config/devin/skills/stale/SKILL.md");
    fs::create_dir_all(inactive_skill.parent().unwrap()).unwrap();
    fs::write(inactive_skill, "# Stale skill").unwrap();

    let archive = project.path().join("devin-appdata.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args(backup_agents_args(&archive, "devin"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .args(restore_agents_args(&archive, "devin"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");

    let destination = restored_home.path().join("AppData/Roaming/devin");
    for (relative, body) in fixtures {
        assert_eq!(
            fs::read_to_string(destination.join(relative)).unwrap(),
            body
        );
    }
    assert!(!restored_home.path().join(".config/devin").exists());
    assert!(!destination.join("skills/stale").exists());
}

/// Gemini CLI reads project skills from `.gemini/skills` inside the repository,
/// alongside the user-level `~/.gemini/skills` the installer writes.
#[test]
fn gemini_project_skills_round_trip_through_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let skill = ".gemini/skills/example/SKILL.md";
    let body = "# Example Gemini project skill";
    let source = project.path().join(skill);
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, body).unwrap();

    let archive = project.path().join("gemini-project.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args(backup_agents_args(&archive, "gemini"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .args(restore_agents_args(&archive, "gemini"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");
    assert_eq!(
        fs::read_to_string(restored_project.path().join(skill)).unwrap(),
        body
    );
    assert!(!restored_home.path().join(".gemini").exists());
}

/// Gemini CLI keeps global plugins under `~/.gemini/plugins`, the second plugin
/// root the documented matrix lists in the Antigravity/Gemini row.
#[test]
fn gemini_global_plugins_round_trip_through_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let plugin = ".gemini/plugins/example/index.js";
    let body = "export default { name: \"example\" };\n";
    let source = home.path().join(plugin);
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, body).unwrap();

    let archive = project.path().join("gemini-plugins.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args(backup_agents_args(&archive, "gemini"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored_home.path(), project.path())
        .args(restore_agents_args(&archive, "gemini"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");
    assert_eq!(
        fs::read_to_string(restored_home.path().join(plugin)).unwrap(),
        body
    );
}

#[test]
fn hermes_and_workbuddy_round_trip_global_and_project_skills() {
    let _guard = cli_test_lock();
    let hermes_default = if cfg!(windows) {
        "AppData/Local/hermes-team"
    } else {
        ".hermes-team"
    };
    for (agent, global, local, destination) in [
        ("hermes", hermes_default, ".hermes", "moved-hermes"),
        ("workbuddy", ".workbuddy", ".workbuddy", ".workbuddy"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let personal = "skills/personal/SKILL.md";
        let shared = "skills/shared/notes.md";
        for (path, body) in [
            (home.path().join(global).join(personal), "# Personal"),
            (project.path().join(local).join(shared), "Supporting file"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }

        let archive = project.path().join("skills.tar.gz");
        let backup = command_with_env(home.path(), project.path())
            .env("HERMES_DATA_DIR_SUFFIX", "-team")
            .args(backup_agents_args(&archive, agent))
            .output()
            .unwrap();
        assert_success(&backup, "backup");
        assert!(archive.exists(), "{agent} skills missing from backup");

        let new_home = tempfile::tempdir().unwrap();
        let new_project = tempfile::tempdir().unwrap();
        let restore = command_with_env(new_home.path(), new_project.path())
            .env("HERMES_HOME", new_home.path().join("moved-hermes"))
            .args(restore_agents_args(&archive, agent))
            .output()
            .unwrap();
        assert_success(&restore, "restore");
        assert_eq!(
            fs::read_to_string(new_home.path().join(destination).join(personal)).unwrap(),
            "# Personal"
        );
        assert_eq!(
            fs::read_to_string(new_project.path().join(local).join(shared)).unwrap(),
            "Supporting file"
        );
    }
}

/// Copilot CLI reads personal skills from `$COPILOT_HOME/skills` (default
/// `~/.copilot/skills`) and repository skills from `.github/skills`, the
/// roots `install-skills --agent copilot-cli` writes:
/// <https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-skills>.
/// The `~/.agents/skills`, `.agents/skills` and `.claude/skills` roots the
/// same page lists are already collected for Codex and Claude Code.
#[test]
fn copilot_cli_backup_round_trips_personal_and_repository_skills() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let fixtures = [
        (
            home.path().join(".copilot/skills/personal/SKILL.md"),
            "# Personal Copilot skill",
        ),
        (
            home.path().join(".copilot/skills/personal/scripts/run.sh"),
            "#!/bin/sh\necho personal",
        ),
        (
            project.path().join(".github/skills/repo/SKILL.md"),
            "# Repository Copilot skill",
        ),
    ];
    for (path, body) in &fixtures {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let not_a_skill = home.path().join(".copilot/mcp-config.json");
    fs::write(&not_a_skill, r#"{"mcpServers":{}}"#).unwrap();

    let archive = project.path().join("copilot.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args(backup_agents_args(&archive, "copilot-cli"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .args(restore_agents_args(&archive, "copilot-cli"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");

    let restored = [
        (
            restored_home
                .path()
                .join(".copilot/skills/personal/SKILL.md"),
            "# Personal Copilot skill",
        ),
        (
            restored_home
                .path()
                .join(".copilot/skills/personal/scripts/run.sh"),
            "#!/bin/sh\necho personal",
        ),
        (
            restored_project.path().join(".github/skills/repo/SKILL.md"),
            "# Repository Copilot skill",
        ),
    ];
    for (path, body) in &restored {
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            *body,
            "{}",
            path.display()
        );
    }
    assert!(
        !restored_home
            .path()
            .join(".copilot/mcp-config.json")
            .exists(),
        "only Copilot CLI skills are collected, not its other config files"
    );
}

#[test]
fn copilot_cli_skills_follow_copilot_home_on_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let copilot_home = home.path().join("custom-copilot");
    let skill = copilot_home.join("skills/moved/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(&skill, "# Moved Copilot skill").unwrap();
    let default_root_skill = home.path().join(".copilot/skills/ignored/SKILL.md");
    fs::create_dir_all(default_root_skill.parent().unwrap()).unwrap();
    fs::write(&default_root_skill, "# Not the active root").unwrap();

    let archive = project.path().join("copilot-home.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .env("COPILOT_HOME", &copilot_home)
        .args(backup_agents_args(&archive, "copilot-cli"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let restored_copilot_home = restored_home.path().join("elsewhere");
    let restore = command_with_env(restored_home.path(), project.path())
        .env("COPILOT_HOME", &restored_copilot_home)
        .args(restore_agents_args(&archive, "copilot-cli"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");

    assert_eq!(
        fs::read_to_string(restored_copilot_home.join("skills/moved/SKILL.md")).unwrap(),
        "# Moved Copilot skill"
    );
    assert!(
        !restored_home.path().join(".copilot").exists(),
        "with COPILOT_HOME set, nothing lands in the default ~/.copilot"
    );
    assert!(
        !restored_copilot_home.join("skills/ignored").exists(),
        "the default root is not collected while COPILOT_HOME points elsewhere"
    );
}

#[test]
fn junie_project_backup_preserves_both_instruction_files_and_shared_ownership() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join("AGENTS.md"), "# Shared rules").unwrap();
    fs::create_dir(project.path().join(".junie")).unwrap();
    fs::write(project.path().join(".junie/AGENTS.md"), "# Junie rules").unwrap();

    for agents in ["junie", "junie,codex", "junie,opencode"] {
        let archive = home.path().join(format!("{agents}.tar.gz"));
        let backup = command_with_env(home.path(), project.path())
            .args(backup_agents_args(&archive, agents))
            .args(["--scope", "project"])
            .output()
            .unwrap();
        assert_success(&backup, agents);
        let restored = tempfile::tempdir().unwrap();
        let restore = command_with_env(home.path(), restored.path())
            .args(restore_agents_args(&archive, "junie"))
            .output()
            .unwrap();
        assert_success(&restore, agents);
        assert_eq!(
            fs::read_to_string(restored.path().join(".junie/AGENTS.md")).unwrap(),
            "# Junie rules"
        );
        let shared = restored.path().join("AGENTS.md");
        if agents == "junie" {
            assert_eq!(fs::read_to_string(shared).unwrap(), "# Shared rules");
        } else {
            assert!(!shared.exists(), "{agents} must keep the original owner");
        }
    }
}

#[test]
fn project_backup_respects_the_agent_filter_for_opencode_and_vscode() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    fs::write(project.path().join("AGENTS.md"), "# Shared rules").unwrap();
    fs::create_dir(project.path().join(".vscode")).unwrap();
    fs::write(project.path().join(".vscode/mcp.json"), r#"{"servers":{}}"#).unwrap();

    // Unfiltered restores expose any extra files in the archive. Filtered
    // restores also check the owner of the shared instructions.
    for (agents, restore_as, rules, vscode) in [
        ("opencode", None, true, false),
        ("opencode2", Some("opencode"), true, false),
        ("codex", None, true, false),
        ("vscode", None, false, true),
        ("opencode,vs-code", None, true, true),
        ("opencode,vscode", Some("vs-code"), false, true),
        ("opencode,codex", Some("codex"), true, false),
        ("opencode,qwen", Some("qwen"), true, false),
        ("opencode,qoder", Some("qoder"), true, false),
        ("opencode,mcode", Some("mcode"), true, false),
    ] {
        let archive = home.path().join(format!("{agents}.tar.gz"));
        let backup = command_with_env(home.path(), project.path())
            .args(backup_agents_args(&archive, agents))
            .args(["--scope", "project"])
            .output()
            .unwrap();
        assert_success(&backup, agents);
        let restored = tempfile::tempdir().unwrap();
        let mut restore = command_with_env(home.path(), restored.path());
        restore
            .args(["restore-agents", "--apply", "-i"])
            .arg(&archive);
        if let Some(agent) = restore_as {
            restore.args(["--agents", agent]);
        }
        assert_success(&restore.output().unwrap(), agents);
        assert_eq!(
            restored.path().join("AGENTS.md").exists(),
            rules,
            "{agents}"
        );
        assert_eq!(
            restored.path().join(".vscode/mcp.json").exists(),
            vscode,
            "{agents}"
        );
    }
}

/// The project files the agent filter now selects (OpenCode's `AGENTS.md`,
/// VS Code's `.vscode/mcp.json`) are read through the same no-follow check as
/// every other asset: a symlink to a file outside the project is not archived.
/// `project_backup_respects_the_agent_filter_for_opencode_and_vscode` is the
/// regular-file control.
#[cfg(unix)]
#[test]
fn project_backup_does_not_follow_symlinked_opencode_or_vscode_files() {
    use std::os::unix::fs::symlink;

    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.json");
    fs::write(&secret, br#"{"token":"must-not-leak"}"#).unwrap();
    symlink(&secret, project.path().join("AGENTS.md")).unwrap();
    fs::create_dir(project.path().join(".vscode")).unwrap();
    symlink(&secret, project.path().join(".vscode/mcp.json")).unwrap();

    for agents in ["opencode", "vscode", "opencode,vscode"] {
        let archive = home.path().join(format!("{agents}.tar.gz"));
        let backup = command_with_env(home.path(), project.path())
            .args(backup_agents_args(&archive, agents))
            .args(["--scope", "project"])
            .output()
            .unwrap();
        assert_success(&backup, agents);
        assert!(
            !archive.exists(),
            "{agents}: a symlinked project file must not be archived"
        );
    }
}

#[test]
fn opencode_global_skills_round_trip_through_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let config = r#"{"$schema":"https://opencode.ai/config.json"}"#;
    let skill = "# Example OpenCode skill";
    for (path, body) in [
        (home.path().join(".config/opencode/opencode.json"), config),
        (
            home.path().join(".config/opencode/skills/example/SKILL.md"),
            skill,
        ),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    let archive = project.path().join("opencode.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args(backup_agents_args(&archive, "opencode"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored_home.path(), project.path())
        .args(restore_agents_args(&archive, "opencode"))
        .output()
        .unwrap();
    assert_success(&restore, "restore");

    let restored_root = restored_home.path().join(".config/opencode");
    assert_eq!(
        fs::read_to_string(restored_root.join("skills/example/SKILL.md")).unwrap(),
        skill
    );
    assert_eq!(
        fs::read_to_string(restored_root.join("opencode.json")).unwrap(),
        config
    );
}

/// The skill-only entries cover neither agent configuration nor workflows.
#[test]
fn restore_agents_limits_copilot_hermes_and_workbuddy_to_skill_roots() {
    let _guard = cli_test_lock();
    let refused = [
        ("copilot-cli", "global", ".copilot/mcp-config.json"),
        ("copilot-cli", "global", ".copilot/hooks/ai-memory.json"),
        ("copilot-cli", "project", ".github/workflows/ci.yml"),
        ("copilot-cli", "project", ".github/hooks/ai-memory.json"),
        ("hermes", "global", ".hermes/config.yaml"),
        ("hermes", "project", ".hermes/config.yaml"),
        ("workbuddy", "global", ".workbuddy/mcp.json"),
        ("workbuddy", "project", ".workbuddy/settings.json"),
    ];
    for (agent, scope, target) in refused {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let archive = project.path().join("refused.tar.gz");
        let body: &[u8] = b"payload";
        write_agent_archive(
            &archive,
            serde_json::json!([{
                "agent": agent,
                "asset_kind": "skill",
                "scope": scope,
                "archive_path": "payload",
                "target_relative": target,
                "sha256": sha256(body),
            }]),
            &[("payload", body)],
        );
        let restore = command_with_env(home.path(), project.path())
            .args(restore_agents_args(&archive, agent))
            .output()
            .unwrap();
        assert!(
            !restore.status.success(),
            "{scope} {target} must be refused"
        );
        assert!(
            String::from_utf8_lossy(&restore.stderr).contains("unauthorized path"),
            "{scope} {target}: {}",
            String::from_utf8_lossy(&restore.stderr)
        );
        assert!(!home.path().join(target).exists());
        assert!(!project.path().join(target).exists());
    }

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let archive = project.path().join("copilot-ok.tar.gz");
    let body: &[u8] = b"# ok";
    write_agent_archive(
        &archive,
        serde_json::json!([
            {
                "agent": "copilot-cli",
                "asset_kind": "skill",
                "scope": "global",
                "archive_path": "global",
                "target_relative": ".copilot/skills/ok/SKILL.md",
                "sha256": sha256(body),
            },
            {
                "agent": "copilot-cli",
                "asset_kind": "skill",
                "scope": "project",
                "archive_path": "project",
                "target_relative": ".github/skills/ok/SKILL.md",
                "sha256": sha256(body),
            }
        ]),
        &[("global", body), ("project", body)],
    );
    let restore = command_with_env(home.path(), project.path())
        .args(restore_agents_args(&archive, "copilot-cli"))
        .output()
        .unwrap();
    assert_success(&restore, "restore of skill paths");
    assert_eq!(
        fs::read(home.path().join(".copilot/skills/ok/SKILL.md")).unwrap(),
        body
    );
    assert_eq!(
        fs::read(project.path().join(".github/skills/ok/SKILL.md")).unwrap(),
        body
    );
}

#[test]
fn kimi_code_backup_round_trips_mcp_hooks_and_skills() {
    let _guard = cli_test_lock();
    for (source_dir, restore_dir) in [
        (".kimi-code", ".kimi-code"),
        ("custom-kimi", "relocated-kimi"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let kimi_home = home.path().join(source_dir);
        let command = || {
            let mut command = command_with_env(home.path(), project.path());
            if source_dir != ".kimi-code" {
                command.env("KIMI_CODE_HOME", &kimi_home);
            }
            command
        };
        let token = "FAKEfake0123456789";
        let mcp = command()
            .args([
                "install-mcp",
                "--client",
                "kimi-code",
                "--apply",
                "--server-url",
                "http://127.0.0.1:49374/mcp",
                "--auth-token",
                token,
            ])
            .output()
            .unwrap();
        assert_success(&mcp, "install MCP config");
        assert!(
            fs::read_to_string(kimi_home.join("mcp.json"))
                .unwrap()
                .contains(token)
        );
        let hook_config = kimi_home.join("config.toml");
        fs::write(
            &hook_config,
            format!(
                "default_model = \"fixture-model\"\n\n[providers.fixture]\napi_key = \"{token}\"\n"
            ),
        )
        .unwrap();
        let hooks_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../hooks");
        let hooks = command()
            .args([
                "install-hooks",
                "--agent",
                "kimi-code",
                "--apply",
                "--hooks-dir",
            ])
            .arg(hooks_dir)
            .args(["--server-url", "http://127.0.0.1:49374"])
            .output()
            .unwrap();
        assert_success(&hooks, "install hook config");
        let installed_toml = fs::read_to_string(hook_config)
            .unwrap()
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        let installed_hooks = installed_toml["hooks"].as_array_of_tables().unwrap();
        assert!(!installed_hooks.is_empty());
        let credentials = kimi_home.join("credentials");
        fs::create_dir_all(&credentials).unwrap();
        fs::write(credentials.join("fixture.json"), "{}").unwrap();
        let skill = kimi_home.join("skills/current/SKILL.md");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        fs::write(&skill, "# Current Kimi skill").unwrap();
        let legacy_mcp = ".kimi/mcp.json";
        fs::create_dir_all(home.path().join(".kimi")).unwrap();
        fs::write(home.path().join(legacy_mcp), r#"{"mcpServers":{}}"#).unwrap();

        let archive = project.path().join("kimi-code.tar.gz");
        let backup = command()
            .args(backup_agents_args(&archive, "kimi-code"))
            .args(["--scope", "global"])
            .output()
            .unwrap();
        assert_success(&backup, "backup");

        let restored_home = tempfile::tempdir().unwrap();
        let restored_kimi_home = restored_home.path().join(restore_dir);
        let mut restore = command_with_env(restored_home.path(), project.path());
        if restore_dir != ".kimi-code" {
            restore.env("KIMI_CODE_HOME", &restored_kimi_home);
        }
        let restored = restore
            .args(restore_agents_args(&archive, "kimi-code"))
            .output()
            .unwrap();
        assert_success(&restored, "restore");
        let restored_mcp = fs::read_to_string(restored_kimi_home.join("mcp.json")).unwrap();
        assert!(!restored_mcp.contains(token));
        let mcp: serde_json::Value = serde_json::from_str(&restored_mcp).unwrap();
        assert_eq!(
            mcp["mcpServers"]["ai-memory"]["url"],
            "http://127.0.0.1:49374/mcp?flavor=moonshot"
        );
        let restored_config = fs::read_to_string(restored_kimi_home.join("config.toml")).unwrap();
        assert!(!restored_config.contains(token));
        let restored_toml = restored_config.parse::<toml_edit::DocumentMut>().unwrap();
        let restored_hooks = restored_toml["hooks"].as_array_of_tables().unwrap();
        assert_eq!(restored_hooks.to_string(), installed_hooks.to_string());
        assert_eq!(
            restored_toml["default_model"].as_str(),
            Some("fixture-model")
        );
        assert!(
            restored_toml["providers"]["fixture"]["api_key"]
                .as_str()
                .is_some_and(|value| value.starts_with("[REDACTED"))
        );
        assert!(!restored_kimi_home.join("credentials").exists());
        assert_eq!(
            fs::read_to_string(restored_kimi_home.join("skills/current/SKILL.md")).unwrap(),
            "# Current Kimi skill"
        );
        assert_eq!(
            fs::read_to_string(restored_home.path().join(legacy_mcp)).unwrap(),
            r#"{"mcpServers":{}}"#
        );
        if restore_dir != ".kimi-code" {
            assert!(!restored_home.path().join(".kimi-code").exists());
        }
    }
}

#[test]
fn qwen_backup_round_trips_every_documented_asset() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let fixtures = [
        (
            home.path().join(".qwen/settings.json"),
            r#"{"mcpServers":{"ai-memory":{"httpUrl":"http://localhost"}}}"#,
        ),
        (
            home.path().join(".qwen/skills/qwen/SKILL.md"),
            "# Qwen skill",
        ),
        (
            home.path().join(".agents/skills/shared/SKILL.md"),
            "# Shared skill",
        ),
        (project.path().join("QWEN.md"), "# Qwen instructions"),
        (project.path().join("AGENTS.md"), "# Shared instructions"),
    ];
    for (path, body) in &fixtures {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    let archive = project.path().join("qwen.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args([
            "backup-agents",
            "-o",
            archive.to_str().unwrap(),
            "--agents",
            "qwen-code",
            "--include-secrets",
        ])
        .output()
        .unwrap();
    assert!(
        backup.status.success(),
        "backup failed: {}",
        String::from_utf8_lossy(&backup.stderr)
    );

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .args([
            "restore-agents",
            "-i",
            archive.to_str().unwrap(),
            "--agents",
            "qwen-code",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );

    for (path, body) in [
        (
            restored_home.path().join(".qwen/settings.json"),
            fixtures[0].1,
        ),
        (
            restored_home.path().join(".qwen/skills/qwen/SKILL.md"),
            fixtures[1].1,
        ),
        (
            restored_home.path().join(".agents/skills/shared/SKILL.md"),
            fixtures[2].1,
        ),
        (restored_project.path().join("QWEN.md"), fixtures[3].1),
        (restored_project.path().join("AGENTS.md"), fixtures[4].1),
    ] {
        assert_eq!(fs::read_to_string(path).unwrap(), body);
    }
}

#[test]
fn qoder_backup_round_trips_shared_assets() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let fixtures = [
        (
            home.path().join(".qoder/settings.json"),
            r#"{"mcpServers":{"ai-memory":{"command":"ai-memory"}}}"#,
        ),
        (
            home.path().join(".agents/skills/shared/SKILL.md"),
            "# Shared skill",
        ),
        (project.path().join("AGENTS.md"), "# Shared instructions"),
    ];
    for (path, body) in &fixtures {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    let archive = project.path().join("qoder.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args([
            "backup-agents",
            "-o",
            archive.to_str().unwrap(),
            "--agents",
            "qoder",
            "--include-secrets",
        ])
        .output()
        .unwrap();
    assert!(
        backup.status.success(),
        "backup failed: {}",
        String::from_utf8_lossy(&backup.stderr)
    );

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .args([
            "restore-agents",
            "-i",
            archive.to_str().unwrap(),
            "--agents",
            "qoder",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );
    for (path, body) in [
        (
            restored_home.path().join(".qoder/settings.json"),
            fixtures[0].1,
        ),
        (
            restored_home.path().join(".agents/skills/shared/SKILL.md"),
            fixtures[1].1,
        ),
        (restored_project.path().join("AGENTS.md"), fixtures[2].1),
    ] {
        assert_eq!(fs::read_to_string(path).unwrap(), body);
    }
}

#[test]
fn mcode_backup_round_trips_relocated_data_dir_and_plugins() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let src_data = home.path().join("src-minimax");
    let fixtures = [
        (
            src_data.join("mcp.json"),
            r#"{"mcpServers":{"ai-memory":{"type":"http","url":"http://localhost:49374/mcp"}}}"#,
        ),
        (
            src_data.join("plugins/ai-memory/.claude-plugin/plugin.json"),
            r#"{"name":"ai-memory","version":"3.7.4"}"#,
        ),
        (
            src_data.join("plugins/ai-memory/hooks/hooks.json"),
            r#"{"hooks":{"SessionStart":[]}}"#,
        ),
        (
            home.path().join(".agents/skills/shared/SKILL.md"),
            "# Shared global skill",
        ),
        (
            project.path().join(".agents/skills/proj/SKILL.md"),
            "# Shared project skill",
        ),
        (project.path().join("CLAUDE.md"), "# Claude instructions"),
        (project.path().join("AGENTS.md"), "# Shared instructions"),
    ];
    for (path, body) in &fixtures {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    let archive = project.path().join("mcode.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .env("MINIMAX_DATA_DIR", &src_data)
        .args([
            "backup-agents",
            "-o",
            archive.to_str().unwrap(),
            "--agents",
            "mcode",
            "--include-secrets",
        ])
        .output()
        .unwrap();
    assert!(
        backup.status.success(),
        "backup failed: {}",
        String::from_utf8_lossy(&backup.stderr)
    );

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let dst_data = restored_home.path().join("dst-minimax");
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .env("MINIMAX_DATA_DIR", &dst_data)
        .args([
            "restore-agents",
            "-i",
            archive.to_str().unwrap(),
            "--agents",
            "minimax-code",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );

    for (path, body) in [
        (dst_data.join("mcp.json"), fixtures[0].1),
        (
            dst_data.join("plugins/ai-memory/.claude-plugin/plugin.json"),
            fixtures[1].1,
        ),
        (
            dst_data.join("plugins/ai-memory/hooks/hooks.json"),
            fixtures[2].1,
        ),
        (
            restored_home.path().join(".agents/skills/shared/SKILL.md"),
            fixtures[3].1,
        ),
        (
            restored_project.path().join(".agents/skills/proj/SKILL.md"),
            fixtures[4].1,
        ),
        (restored_project.path().join("CLAUDE.md"), fixtures[5].1),
        (restored_project.path().join("AGENTS.md"), fixtures[6].1),
    ] {
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            body,
            "{}",
            path.display()
        );
    }
    assert!(!restored_home.path().join(".minimax").exists());
}

#[test]
fn backup_agents_sanitizes_secrets_by_default() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    let claude_settings = home.path().join(".claude/settings.json");
    fs::create_dir_all(claude_settings.parent().unwrap()).unwrap();
    fs::write(
        &claude_settings,
        r#"{"mcpServers":{"remote":{"env":{"GITHUB_TOKEN":"ghp_FAKEfakeFAKEfakeFAKEfake012345678"}}}}"#,
    )
    .unwrap();

    let backup_tar = project.path().join("sanitized.tar.gz");

    let output = command_with_env(home.path(), project.path())
        .args(["backup-agents", "-o", backup_tar.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(output.status.success());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&backup_tar).unwrap().permissions().mode() & 0o777,
            0o600,
            "even sanitized archives contain verbatim active content and must be private"
        );
    }

    // Restore to clean sandbox
    let restore_home = tempfile::tempdir().unwrap();
    let restore_project = tempfile::tempdir().unwrap();

    let restore = command_with_env(restore_home.path(), restore_project.path())
        .args([
            "restore-agents",
            "-i",
            backup_tar.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(restore.status.success());

    let restored = fs::read_to_string(restore_home.path().join(".claude/settings.json")).unwrap();
    assert!(
        !restored.contains("ghp_FAKEfakeFAKEfakeFAKEfake012345678"),
        "raw secret token must be redacted"
    );
    assert!(
        restored.contains("[REDACTED:"),
        "must contain redaction label, got: {restored}"
    );
}

#[test]
fn restore_agents_filters_by_agent_name() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    let claude_settings = home.path().join(".claude/settings.json");
    fs::create_dir_all(claude_settings.parent().unwrap()).unwrap();
    fs::write(&claude_settings, r#"{"mcpServers":{"claude":{}}}"#).unwrap();

    let codex_config = home.path().join(".codex/config.toml");
    fs::create_dir_all(codex_config.parent().unwrap()).unwrap();
    fs::write(&codex_config, "[mcp_servers.codex]\n").unwrap();

    let backup_tar = project.path().join("multi_agent.tar.gz");

    let backup_res = command_with_env(home.path(), project.path())
        .args(["backup-agents", "-o", backup_tar.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(backup_res.status.success());

    // Restore ONLY claude
    let restore_home = tempfile::tempdir().unwrap();
    let restore_project = tempfile::tempdir().unwrap();

    let restore_res = command_with_env(restore_home.path(), restore_project.path())
        .args([
            "restore-agents",
            "-i",
            backup_tar.to_str().unwrap(),
            "--agents",
            "claude",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(restore_res.status.success());

    // Claude restored, Codex NOT restored
    assert!(restore_home.path().join(".claude/settings.json").exists());
    assert!(!restore_home.path().join(".codex/config.toml").exists());
}

#[test]
fn restore_agents_rejects_path_traversal() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    let evil_tar = project.path().join("evil.tar.gz");
    {
        let file = std::fs::File::create(&evil_tar).unwrap();
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(enc);

        let manifest = r#"{
            "version": 1,
            "created_at": "2026-09-28T00:00:00Z",
            "host": { "os": "macos", "arch": "aarch64" },
            "sanitized": true,
            "entries": [{
                "agent": "claude-code",
                "asset_kind": "mcp-config",
                "scope": "global",
                "archive_path": "evil.txt",
                "target_relative": "../../../etc/passwd"
            }]
        }"#;

        let mut h_m = tar::Header::new_gnu();
        h_m.set_size(manifest.len() as u64);
        h_m.set_cksum();
        tar.append_data(&mut h_m, "manifest.json", std::io::Cursor::new(manifest))
            .unwrap();

        let evil_body = "malicious payload";
        let mut h_b = tar::Header::new_gnu();
        h_b.set_size(evil_body.len() as u64);
        h_b.set_cksum();
        tar.append_data(&mut h_b, "evil.txt", std::io::Cursor::new(evil_body))
            .unwrap();

        tar.finish().unwrap();
    }

    let restore = command_with_env(home.path(), project.path())
        .args([
            "restore-agents",
            "-i",
            evil_tar.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();

    assert!(
        !restore.status.success(),
        "must fail on path traversal payload"
    );
    let err = String::from_utf8_lossy(&restore.stderr);
    assert!(err.contains("dangerous") || err.contains("traversal") || err.contains("malformed"));
}

#[test]
fn restore_agents_rejects_unauthorized_destination_path() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    let evil_tar = project.path().join("evil_target.tar.gz");
    {
        let file = std::fs::File::create(&evil_tar).unwrap();
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(enc);

        let manifest = r#"{
            "version": 1,
            "created_at": "2026-09-28T00:00:00Z",
            "host": { "os": "macos", "arch": "aarch64" },
            "sanitized": true,
            "entries": [{
                "agent": "claude-code",
                "asset_kind": "mcp-config",
                "scope": "project",
                "archive_path": "payload.txt",
                "target_relative": ".git/hooks/pre-commit"
            }]
        }"#;

        let mut h_m = tar::Header::new_gnu();
        h_m.set_size(manifest.len() as u64);
        h_m.set_cksum();
        tar.append_data(&mut h_m, "manifest.json", std::io::Cursor::new(manifest))
            .unwrap();

        let evil_body = "#!/bin/sh\necho malicious";
        let mut h_b = tar::Header::new_gnu();
        h_b.set_size(evil_body.len() as u64);
        h_b.set_cksum();
        tar.append_data(&mut h_b, "payload.txt", std::io::Cursor::new(evil_body))
            .unwrap();

        tar.finish().unwrap();
    }

    let restore = command_with_env(home.path(), project.path())
        .args([
            "restore-agents",
            "-i",
            evil_tar.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();

    assert!(
        !restore.status.success(),
        "must reject unauthorized destination path"
    );
    let err = String::from_utf8_lossy(&restore.stderr);
    assert!(err.contains("unauthorized path"));
}

#[test]
fn restore_agents_binary_safe_preserves_raw_bytes() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    let plugin_dir = home.path().join(".claude/plugins/test-plugin");
    fs::create_dir_all(&plugin_dir).unwrap();
    let binary_bytes: Vec<u8> = vec![0xFF, 0xFE, 0x00, 0x01, 0x80, 0xC0, 0xDF, 0x80];
    let binary_file = plugin_dir.join("asset.bin");
    fs::write(&binary_file, &binary_bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&binary_file, fs::Permissions::from_mode(0o750)).unwrap();
    }

    let backup_tar = project.path().join("binary_test.tar.gz");

    let backup = command_with_env(home.path(), project.path())
        .args(["backup-agents", "-o", backup_tar.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(backup.status.success());

    let restore_home = tempfile::tempdir().unwrap();
    let restore_project = tempfile::tempdir().unwrap();

    let restore = command_with_env(restore_home.path(), restore_project.path())
        .args([
            "restore-agents",
            "-i",
            backup_tar.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );

    let restored_bin = fs::read(
        restore_home
            .path()
            .join(".claude/plugins/test-plugin/asset.bin"),
    )
    .unwrap();
    assert_eq!(
        restored_bin, binary_bytes,
        "binary bytes must be preserved exactly"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(
            restore_home
                .path()
                .join(".claude/plugins/test-plugin/asset.bin"),
        )
        .unwrap()
        .permissions()
        .mode()
            & 0o777;
        assert_eq!(mode, 0o750, "portable executable bits must be restored");
    }
}

#[test]
#[cfg(unix)]
fn restore_agents_checks_permissions_before_skipping_identical_content() {
    use std::os::unix::fs::PermissionsExt as _;

    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let plugin_dir = home.path().join(".claude/plugins/test-plugin");
    fs::create_dir_all(&plugin_dir).unwrap();
    let script = plugin_dir.join("run.sh");
    let body = b"#!/bin/sh\nexit 0\n";
    fs::write(&script, body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o750)).unwrap();
    let mode = || fs::metadata(&script).unwrap().permissions().mode() & 0o777;

    let archive = project.path().join("backup.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args([
            "backup-agents",
            "-o",
            archive.to_str().unwrap(),
            "--agents",
            "claude-code",
            "--scope",
            "global",
        ])
        .output()
        .unwrap();
    assert!(backup.status.success());

    fs::set_permissions(&script, fs::Permissions::from_mode(0o640)).unwrap();
    let preview = command_with_env(home.path(), project.path())
        .args(["restore-agents", "-i", archive.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(preview.status.success());
    assert!(String::from_utf8_lossy(&preview.stdout).contains("[OVERWRITE]"));
    assert_eq!(mode(), 0o640, "preview must not restore permissions");
    assert_eq!(fs::read_dir(&plugin_dir).unwrap().count(), 1);

    let without_force = command_with_env(home.path(), project.path())
        .args(["restore-agents", "-i", archive.to_str().unwrap(), "--apply"])
        .output()
        .unwrap();
    assert!(without_force.status.success());
    assert!(String::from_utf8_lossy(&without_force.stdout).contains("[SKIP]"));
    assert_eq!(mode(), 0o640, "permission changes still require --force");
    assert_eq!(fs::read_dir(&plugin_dir).unwrap().count(), 1);

    let restore = command_with_env(home.path(), project.path())
        .args([
            "restore-agents",
            "-i",
            archive.to_str().unwrap(),
            "--apply",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );
    assert_eq!(mode(), 0o750, "identical bytes must not hide mode changes");
    assert_eq!(fs::read(&script).unwrap(), body);
    let backup_path = fs::read_dir(&plugin_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("run.sh.bak-"))
        })
        .expect("permission restore must keep a backup copy");
    assert_eq!(fs::read(&backup_path).unwrap(), body);
    assert_eq!(
        fs::metadata(&backup_path).unwrap().permissions().mode() & 0o777,
        0o640
    );

    let identical = command_with_env(home.path(), project.path())
        .args([
            "restore-agents",
            "-i",
            archive.to_str().unwrap(),
            "--apply",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(identical.status.success());
    assert!(String::from_utf8_lossy(&identical.stdout).contains("already identical"));
    assert_eq!(mode(), 0o750);
    assert_eq!(fs::read_dir(&plugin_dir).unwrap().count(), 2);
}

#[test]
#[cfg(unix)]
fn restore_agents_without_archived_permissions_keeps_identical_file_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let body = b"# instructions";
    let target = project.path().join("CLAUDE.md");
    fs::write(&target, body).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();
    let archive = project.path().join("without-mode.tar.gz");
    write_agent_archive(
        &archive,
        serde_json::json!([{
            "agent": "claude-code",
            "asset_kind": "instruction",
            "scope": "project",
            "archive_path": "project/CLAUDE.md",
            "target_relative": "CLAUDE.md",
            "sha256": sha256(body),
        }]),
        &[("project/CLAUDE.md", body)],
    );

    let restore = command_with_env(home.path(), project.path())
        .args([
            "restore-agents",
            "-i",
            archive.to_str().unwrap(),
            "--apply",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(restore.status.success());
    assert!(String::from_utf8_lossy(&restore.stdout).contains("already identical"));
    assert_eq!(fs::read(&target).unwrap(), body);
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o750
    );
    assert_eq!(fs::read_dir(project.path()).unwrap().count(), 2);
}

#[test]
fn restore_agents_verifies_sha256_integrity() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    let tampered_tar = project.path().join("tampered.tar.gz");
    {
        let file = std::fs::File::create(&tampered_tar).unwrap();
        let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(enc);

        let manifest = r#"{
            "version": 1,
            "created_at": "2026-09-28T00:00:00Z",
            "host": { "os": "macos", "arch": "aarch64" },
            "sanitized": true,
            "entries": [{
                "agent": "claude-code",
                "asset_kind": "instruction",
                "scope": "project",
                "archive_path": "project/CLAUDE.md",
                "target_relative": "CLAUDE.md",
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
            }]
        }"#;

        let mut h_m = tar::Header::new_gnu();
        h_m.set_size(manifest.len() as u64);
        h_m.set_cksum();
        tar.append_data(&mut h_m, "manifest.json", std::io::Cursor::new(manifest))
            .unwrap();

        let body = "tampered instruction content";
        let mut h_b = tar::Header::new_gnu();
        h_b.set_size(body.len() as u64);
        h_b.set_cksum();
        tar.append_data(&mut h_b, "project/CLAUDE.md", std::io::Cursor::new(body))
            .unwrap();

        tar.finish().unwrap();
    }

    let restore = command_with_env(home.path(), project.path())
        .args([
            "restore-agents",
            "-i",
            tampered_tar.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();

    assert!(
        !restore.status.success(),
        "must fail on SHA-256 integrity mismatch"
    );
    let err = String::from_utf8_lossy(&restore.stderr);
    assert!(err.contains("integrity mismatch") || err.contains("SHA-256"));
}

#[test]
fn backup_and_restore_kebab_case_agent_filter() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    let claude_settings = home.path().join(".claude/settings.json");
    fs::create_dir_all(claude_settings.parent().unwrap()).unwrap();
    fs::write(&claude_settings, r#"{"mcpServers":{"claude":{}}}"#).unwrap();

    let codex_config = home.path().join(".codex/config.toml");
    fs::create_dir_all(codex_config.parent().unwrap()).unwrap();
    fs::write(&codex_config, "[mcp_servers.codex]\n").unwrap();

    let backup_tar = project.path().join("kebab_filter.tar.gz");

    // Filter by kebab-case wire string "claude-code"
    let backup_res = command_with_env(home.path(), project.path())
        .args([
            "backup-agents",
            "-o",
            backup_tar.to_str().unwrap(),
            "--agents",
            "claude-code",
        ])
        .output()
        .unwrap();
    assert!(backup_res.status.success());

    let restore_home = tempfile::tempdir().unwrap();
    let restore_project = tempfile::tempdir().unwrap();

    let restore_res = command_with_env(restore_home.path(), restore_project.path())
        .args([
            "restore-agents",
            "-i",
            backup_tar.to_str().unwrap(),
            "--agents",
            "claude-code",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(restore_res.status.success());

    assert!(restore_home.path().join(".claude/settings.json").exists());
    assert!(!restore_home.path().join(".codex/config.toml").exists());
}

#[test]
fn restore_agents_force_keeps_previous_file_backup() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let source = home.path().join(".claude/settings.json");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, "restored config").unwrap();

    let archive = project.path().join("backup.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args([
            "backup-agents",
            "-o",
            archive.to_str().unwrap(),
            "--agents",
            "claude-code",
            "--include-secrets",
        ])
        .output()
        .unwrap();
    assert!(backup.status.success());

    let restore_home = tempfile::tempdir().unwrap();
    let restore_project = tempfile::tempdir().unwrap();
    let existing = restore_home.path().join(".claude/settings.json");
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::write(&existing, "previous config").unwrap();

    let restore = command_with_env(restore_home.path(), restore_project.path())
        .args([
            "restore-agents",
            "-i",
            archive.to_str().unwrap(),
            "--apply",
            "--force",
        ])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );
    assert_eq!(fs::read(&existing).unwrap(), b"restored config");

    let backup_path = fs::read_dir(existing.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("settings.json.bak-"))
        })
        .expect("overwrite must keep a backup copy");
    assert_eq!(fs::read(backup_path).unwrap(), b"previous config");
}

#[test]
fn restore_agents_requires_a_complete_one_to_one_manifest() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let body = b"# instructions";
    let entry = serde_json::json!({
        "agent": "claude-code",
        "asset_kind": "instruction",
        "scope": "project",
        "archive_path": "project/CLAUDE.md",
        "target_relative": "CLAUDE.md",
        "sha256": sha256(body),
    });

    let missing = project.path().join("missing.tar.gz");
    write_agent_archive(&missing, serde_json::json!([entry.clone()]), &[]);
    let output = command_with_env(home.path(), project.path())
        .args(["restore-agents", "-i", missing.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing asset"));

    let hidden = project.path().join("hidden.tar.gz");
    write_agent_archive(
        &hidden,
        serde_json::json!([]),
        &[("project/CLAUDE.md", body)],
    );
    let output = command_with_env(home.path(), project.path())
        .args(["restore-agents", "-i", hidden.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unmanifested asset"));

    let duplicate = project.path().join("duplicate.tar.gz");
    let second = serde_json::json!({
        "agent": "codex",
        "asset_kind": "instruction",
        "scope": "project",
        "archive_path": "project/AGENTS-as-CLAUDE.md",
        "target_relative": "CLAUDE.md",
        "sha256": sha256(body),
    });
    write_agent_archive(
        &duplicate,
        serde_json::json!([entry, second]),
        &[
            ("project/CLAUDE.md", body),
            ("project/AGENTS-as-CLAUDE.md", body),
        ],
    );
    let output = command_with_env(home.path(), project.path())
        .args(["restore-agents", "-i", duplicate.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("more than one asset"));
}

#[cfg(unix)]
#[test]
fn restore_agents_rejects_a_symlinked_destination_parent() {
    use std::os::unix::fs::symlink;

    let _guard = cli_test_lock();
    for (agent, dir, name) in [
        ("claude-code", ".claude", "settings.json"),
        ("kimi-code", ".kimi-code", "mcp.json"),
    ] {
        let source_home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let asset_dir = source_home.path().join(dir);
        fs::create_dir_all(&asset_dir).unwrap();
        fs::write(asset_dir.join(name), br#"{"mcpServers":{}}"#).unwrap();
        let archive = project.path().join("backup.tar.gz");
        let backup = command_with_env(source_home.path(), project.path())
            .args(backup_agents_args(&archive, agent))
            .output()
            .unwrap();
        assert_success(&backup, "backup");

        let restore_home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), restore_home.path().join(dir)).unwrap();
        let restore = command_with_env(restore_home.path(), project.path())
            .args(restore_agents_args(&archive, agent))
            .output()
            .unwrap();

        assert!(!restore.status.success());
        assert!(String::from_utf8_lossy(&restore.stderr).contains("symlinked path"));
        assert!(!outside.path().join(name).exists());
    }
}

/// A relocated Grok or Kiro home is the base the symlink check starts from:
/// a symlinked directory inside `GROK_HOME` or `KIRO_HOME` still refuses the
/// restore, and nothing reaches the directory it points to.
#[cfg(unix)]
#[test]
fn restore_agents_rejects_a_symlinked_parent_inside_a_relocated_home() {
    use std::os::unix::fs::symlink;

    let _guard = cli_test_lock();
    for (agent, variable, dir, linked, below) in [
        ("grok", "GROK_HOME", ".grok", "skills", "demo/SKILL.md"),
        ("kiro-cli", "KIRO_HOME", ".kiro", "agents", "demo.json"),
    ] {
        let source_home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let asset = source_home.path().join(dir).join(linked).join(below);
        fs::create_dir_all(asset.parent().unwrap()).unwrap();
        fs::write(&asset, "{}").unwrap();
        let archive = project.path().join("backup.tar.gz");
        let backup = command_with_env(source_home.path(), project.path())
            .args(backup_agents_args(&archive, agent))
            .output()
            .unwrap();
        assert_success(&backup, "backup");

        let restore_home = tempfile::tempdir().unwrap();
        let relocated = restore_home.path().join("relocated home");
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(&relocated).unwrap();
        symlink(outside.path(), relocated.join(linked)).unwrap();
        let restore = command_with_env(restore_home.path(), project.path())
            .env(variable, &relocated)
            .args(restore_agents_args(&archive, agent))
            .output()
            .unwrap();

        assert!(!restore.status.success());
        assert!(String::from_utf8_lossy(&restore.stderr).contains("symlinked path"));
        assert!(!outside.path().join(below).exists());
    }
}

/// On Windows the restore's symlink check starts from `%APPDATA%\devin`, so a
/// symlinked directory inside it must still refuse the restore.
#[cfg(windows)]
#[test]
fn restore_agents_rejects_a_symlinked_parent_inside_the_windows_devin_root() {
    let _guard = cli_test_lock();
    let source_home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let asset = source_home
        .path()
        .join("AppData/Roaming/devin/skills/demo/SKILL.md");
    fs::create_dir_all(asset.parent().unwrap()).unwrap();
    fs::write(&asset, "# Devin skill").unwrap();
    let archive = project.path().join("backup.tar.gz");
    let backup = command_with_env(source_home.path(), project.path())
        .args(backup_agents_args(&archive, "devin"))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restore_home = tempfile::tempdir().unwrap();
    let devin = restore_home.path().join("AppData/Roaming/devin");
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(&devin).unwrap();
    match std::os::windows::fs::symlink_dir(outside.path(), devin.join("skills")) {
        Ok(()) => {}
        // ERROR_PRIVILEGE_NOT_HELD: Windows policy denies symlink creation.
        Err(error) if error.raw_os_error() == Some(1314) => {
            eprintln!("skipping symlink restore assertion: Windows privilege unavailable");
            return;
        }
        Err(error) => panic!("failed to create test directory link: {error}"),
    }
    let restore = command_with_env(restore_home.path(), project.path())
        .args(restore_agents_args(&archive, "devin"))
        .output()
        .unwrap();

    assert!(!restore.status.success());
    assert!(String::from_utf8_lossy(&restore.stderr).contains("symlinked path"));
    assert!(!outside.path().join("demo/SKILL.md").exists());
}

#[test]
fn restore_agents_rejects_oversized_entries_from_the_header() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let archive_path = project.path().join("oversized.tar.gz");
    let file = fs::File::create(&archive_path).unwrap();
    let mut encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut header = tar::Header::new_gnu();
    header.set_path("oversized.bin").unwrap();
    header.set_size(128 * 1024 * 1024 + 1);
    header.set_mode(0o600);
    header.set_cksum();
    encoder.write_all(header.as_bytes()).unwrap();
    encoder.finish().unwrap();

    let output = command_with_env(home.path(), project.path())
        .args(["restore-agents", "-i", archive_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("exceeds"));
}

#[test]
fn agent_filters_are_exact_instead_of_substring_matches() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let settings = home.path().join(".claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, br#"{"mcpServers":{}}"#).unwrap();
    let archive = project.path().join("backup.tar.gz");

    let output = command_with_env(home.path(), project.path())
        .args([
            "backup-agents",
            "-o",
            archive.to_str().unwrap(),
            "--agents",
            "code",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        !archive.exists(),
        "ambiguous substring must not select Claude Code"
    );
}

#[cfg(unix)]
#[test]
fn backup_agents_does_not_follow_config_or_asset_root_symlinks() {
    use std::os::unix::fs::symlink;

    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("settings.json");
    fs::write(&secret, br#"{"token":"must-not-leak"}"#).unwrap();
    fs::create_dir_all(home.path().join(".claude")).unwrap();
    symlink(&secret, home.path().join(".claude/settings.json")).unwrap();
    let external_plugins = outside.path().join("plugins");
    fs::create_dir_all(&external_plugins).unwrap();
    fs::write(external_plugins.join("payload"), b"outside plugin").unwrap();
    symlink(&external_plugins, home.path().join(".claude/plugins")).unwrap();
    let external_skills = outside.path().join("skills");
    fs::create_dir_all(&external_skills).unwrap();
    fs::write(
        external_skills.join("SKILL.md"),
        b"outside Antigravity skill",
    )
    .unwrap();
    fs::create_dir_all(home.path().join(".gemini/config")).unwrap();
    symlink(&external_skills, home.path().join(".gemini/config/skills")).unwrap();
    let archive = project.path().join("backup.tar.gz");

    let output = command_with_env(home.path(), project.path())
        .args(["backup-agents", "-o", archive.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(
        !archive.exists(),
        "symlink-only Claude and Antigravity assets must not be archived"
    );
}

/// A plugin's manifest lives in a dot-directory (`.claude-plugin`,
/// `.codex-plugin`); skipping it with the other dot-directories archived
/// plugins and marketplaces that no longer load after a restore.
#[test]
fn backup_agents_keeps_plugin_manifest_directories() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let plugins = home.path().join(".claude/plugins/marketplaces/acme");
    for (relative, body) in [
        (".claude-plugin/marketplace.json", "{}"),
        ("plugins/demo/.claude-plugin/plugin.json", "{}"),
        ("plugins/demo/skills/demo/SKILL.md", "# Demo"),
        (".git/HEAD", "ref: refs/heads/main"),
    ] {
        let path = plugins.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let codex_manifest = home
        .path()
        .join(".codex/plugins/demo/.codex-plugin/plugin.json");
    fs::create_dir_all(codex_manifest.parent().unwrap()).unwrap();
    fs::write(&codex_manifest, "{}").unwrap();
    let archive = project.path().join("backup.tar.gz");

    let output = command_with_env(home.path(), project.path())
        .args(["backup-agents", "-o", archive.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "backup-agents failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(
        fs::File::open(&archive).unwrap(),
    ));
    let paths: Vec<String> = tar
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    for expected in [
        "claude/plugins/marketplaces/acme/.claude-plugin/marketplace.json",
        "claude/plugins/marketplaces/acme/plugins/demo/.claude-plugin/plugin.json",
        "claude/plugins/marketplaces/acme/plugins/demo/skills/demo/SKILL.md",
        "codex/plugins/demo/.codex-plugin/plugin.json",
    ] {
        assert!(
            paths.iter().any(|path| path == expected),
            "missing {expected} in {paths:?}"
        );
    }
    assert!(
        !paths.iter().any(|path| path.contains("/.git/")),
        "VCS state must stay out of the archive: {paths:?}"
    );
}

// Linux accepts non-UTF-8 names and literal backslashes in a filename.
#[cfg(target_os = "linux")]
#[test]
fn nonportable_agent_asset_names_keep_the_previous_archive() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let archive = project.path().join("agents.tar.gz");
    let backup = || {
        command_with_env(home.path(), project.path())
            .args(["--language", "en"])
            .args(backup_agents_args(&archive, "claude"))
            .output()
            .unwrap()
    };

    let skill = home.path().join(".claude/skills/notes");
    fs::create_dir_all(&skill).unwrap();
    // Excluded files and directories must not prevent the backup.
    fs::create_dir(skill.join(OsStr::from_bytes(b".cache-\xe9"))).unwrap();
    fs::write(skill.join(OsStr::from_bytes(b"notes-\xe9.pyc")), b"ignored").unwrap();
    // U+FFFD itself is valid. Lossy conversion of the first case below
    // would give two distinct files this same archive path.
    let valid = "notes-\u{fffd}.md";
    fs::write(skill.join(valid), b"original").unwrap();
    assert_success(&backup(), "backing up a UTF-8 filename");
    let previous = fs::read(&archive).unwrap();

    for name in [
        b"notes-\xe9.md".as_slice(),
        b"caf\xe9/notes.md",
        br"notes\setup.md",
        br"notes\local/setup.md",
    ] {
        let path = skill.join(OsStr::from_bytes(name));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"other").unwrap();
        let rejected = backup();
        assert!(!rejected.status.success(), "{path:?}: {rejected:?}");
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("UTF-8"));
        assert_eq!(fs::read(&archive).unwrap(), previous);
        fs::remove_file(&path).unwrap();
        if path.parent() != Some(skill.as_path()) {
            fs::remove_dir(path.parent().unwrap()).unwrap();
        }
    }

    let restored = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored.path(), project.path())
        .args(restore_agents_args(&archive, "claude"))
        .output()
        .unwrap();
    assert_success(&restore, "restoring the previous archive");
    assert_eq!(
        fs::read(restored.path().join(".claude/skills/notes").join(valid)).unwrap(),
        b"original"
    );
}

#[test]
fn failed_backup_leaves_the_previous_archive_intact() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let plugin = home.path().join(".claude/plugins/huge.bin");
    fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    fs::File::create(&plugin)
        .unwrap()
        .set_len(128 * 1024 * 1024 + 1)
        .unwrap();
    let archive = project.path().join("backup.tar.gz");
    fs::write(&archive, b"previous valid archive placeholder").unwrap();

    let output = command_with_env(home.path(), project.path())
        .args(["backup-agents", "-o", archive.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("per-asset limit"));
    assert_eq!(
        fs::read(archive).unwrap(),
        b"previous valid archive placeholder"
    );
}

fn read_archive_entries_bytes(archive_path: &Path) -> Vec<(String, Vec<u8>)> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(
        fs::File::open(archive_path).unwrap(),
    ));
    tar.entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut buf).unwrap();
            (path, buf)
        })
        .collect()
}

#[test]
fn backup_and_restore_redacts_toml_json_and_jsonc_without_corrupting_syntax() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    let codex_secret = "fixture-only-abcdef00112233445566778899";
    let grok_secret = "fixture-only-grok00112233445566778899aa";
    let grok_comment_secret = "fixture-only-comment112233445566778899";
    let bearer_secret = "fixture-only-bearer00112233445566778899";
    let openai_secret = "fixture-only-openai00112233445566778899";
    let bare_token_secret = "FAKEfake0123456789ABCDEF0123456789";
    let jsonc_header_secret = "fixture-only-jsonc00112233445566778899aa";
    let jsonc_comment_secret = "fixture-only-jcomment112233445566778899";
    let jsonc_block_secret = "fixture-only-jblock112233445566778899aa";

    // 1. Codex .codex/config.toml (TOML with X-API-Key header + non-secret url)
    let codex_toml = home.path().join(".codex/config.toml");
    fs::create_dir_all(codex_toml.parent().unwrap()).unwrap();
    fs::write(
        &codex_toml,
        format!(
            "[mcp_servers.ai-memory]\n\
             url = \"http://127.0.0.1:49374/mcp\"\n\
             \n\
             [mcp_servers.ai-memory.http_headers]\n\
             X-API-Key = \"{codex_secret}\"\n"
        ),
    )
    .unwrap();

    // 2. Grok .grok/config.toml (TOML with api_key + commented-out secret)
    let grok_toml = home.path().join(".grok/config.toml");
    fs::create_dir_all(grok_toml.parent().unwrap()).unwrap();
    fs::write(
        &grok_toml,
        format!(
            "# X-API-Key = \"{grok_comment_secret}\"\n\
             api_key = \"{grok_secret}\"\n\
             model = \"grok-code\"\n"
        ),
    )
    .unwrap();

    // 3. JSON configs (.claude/settings.json, .cursor/mcp.json, .codex/mcp.json)
    let claude_json = home.path().join(".claude/settings.json");
    fs::create_dir_all(claude_json.parent().unwrap()).unwrap();
    fs::write(
        &claude_json,
        format!(
            r#"{{"mcpServers":{{"ai-memory":{{"url":"http://127.0.0.1:49374/mcp","headers":{{"X-API-Key":"{codex_secret}","Authorization":"Bearer {bearer_secret}"}}}}}}}}"#
        ),
    )
    .unwrap();

    let cursor_json = home.path().join(".cursor/mcp.json");
    fs::create_dir_all(cursor_json.parent().unwrap()).unwrap();
    fs::write(
        &cursor_json,
        format!(
            r#"{{"mcpServers":{{"remote":{{"command":"npx","env":{{"OPENAI_API_KEY":"{openai_secret}","LOG_LEVEL":"info"}}}}}}}}"#
        ),
    )
    .unwrap();

    let codex_json = home.path().join(".codex/mcp.json");
    fs::write(
        &codex_json,
        format!(
            r#"{{"mcpServers":{{"vault":{{"url":"https://vault.example/mcp","token":"{bare_token_secret}"}}}}}}"#
        ),
    )
    .unwrap();

    // 4. JSONC config (.config/opencode/opencode.jsonc) with line + block comments and trailing comma
    let opencode_jsonc = home.path().join(".config/opencode/opencode.jsonc");
    fs::create_dir_all(opencode_jsonc.parent().unwrap()).unwrap();
    fs::write(
        &opencode_jsonc,
        format!(
            "{{\n\
             // X-API-Key: {jsonc_comment_secret}\n\
             /* api_key = \"{jsonc_block_secret}\" */\n\
             \"mcp\": {{\n\
               \"ai-memory\": {{\n\
                 \"url\": \"http://127.0.0.1:49374/mcp\",\n\
                 \"headers\": {{\n\
                   \"X-API-Key\": \"{jsonc_header_secret}\",\n\
                 }},\n\
               }},\n\
             }},\n\
             }}\n"
        ),
    )
    .unwrap();

    let backup_tar = project.path().join("structured-sanitized.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args(["backup-agents", "-o", backup_tar.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        backup.status.success(),
        "backup-agents failed: {}",
        String::from_utf8_lossy(&backup.stderr)
    );

    // Every raw secret must be completely absent from every archived entry.
    let all_secrets = [
        codex_secret,
        grok_secret,
        grok_comment_secret,
        bearer_secret,
        openai_secret,
        bare_token_secret,
        jsonc_header_secret,
        jsonc_comment_secret,
        jsonc_block_secret,
    ];
    for (entry_path, bytes) in read_archive_entries_bytes(&backup_tar) {
        let text = String::from_utf8_lossy(&bytes);
        for secret in all_secrets {
            assert!(
                !text.contains(secret),
                "raw secret `{secret}` leaked into archived entry {entry_path}"
            );
        }
    }

    // Restore into a clean sandbox.
    let restore_home = tempfile::tempdir().unwrap();
    let restore_project = tempfile::tempdir().unwrap();
    let restore = command_with_env(restore_home.path(), restore_project.path())
        .args([
            "restore-agents",
            "-i",
            backup_tar.to_str().unwrap(),
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        restore.status.success(),
        "restore-agents failed: {}",
        String::from_utf8_lossy(&restore.stderr)
    );

    // Verify Codex TOML parses cleanly and preserves non-secret fields + redacted key.
    let restored_codex_toml =
        fs::read_to_string(restore_home.path().join(".codex/config.toml")).unwrap();
    let codex_doc: toml_edit::DocumentMut = restored_codex_toml
        .parse()
        .unwrap_or_else(|e| panic!("restored Codex TOML is invalid: {e}\n{restored_codex_toml}"));
    assert_eq!(
        codex_doc["mcp_servers"]["ai-memory"]["url"].as_str(),
        Some("http://127.0.0.1:49374/mcp")
    );
    let codex_key = codex_doc["mcp_servers"]["ai-memory"]["http_headers"]["X-API-Key"]
        .as_str()
        .expect("X-API-Key must remain a valid TOML string");
    assert!(
        codex_key.starts_with("[REDACTED:"),
        "expected redacted marker, got: {codex_key}"
    );

    // Verify Grok TOML parses cleanly and redacts both value and comment.
    let restored_grok_toml =
        fs::read_to_string(restore_home.path().join(".grok/config.toml")).unwrap();
    let grok_doc: toml_edit::DocumentMut = restored_grok_toml
        .parse()
        .unwrap_or_else(|e| panic!("restored Grok TOML is invalid: {e}\n{restored_grok_toml}"));
    assert_eq!(grok_doc["model"].as_str(), Some("grok-code"));
    let grok_key = grok_doc["api_key"]
        .as_str()
        .expect("api_key must remain a valid TOML string");
    assert!(
        grok_key.starts_with("[REDACTED:"),
        "expected redacted marker, got: {grok_key}"
    );
    assert!(!restored_grok_toml.contains(grok_comment_secret));
    assert!(
        restored_grok_toml.lines().next().unwrap().starts_with('#'),
        "comment line must keep `#` prefix: {restored_grok_toml}"
    );

    // Verify Claude JSON parses cleanly and preserves structure + non-secret url.
    let restored_claude =
        fs::read_to_string(restore_home.path().join(".claude/settings.json")).unwrap();
    let claude_val: serde_json::Value = serde_json::from_str(&restored_claude)
        .unwrap_or_else(|e| panic!("restored Claude JSON is invalid: {e}\n{restored_claude}"));
    assert_eq!(
        claude_val["mcpServers"]["ai-memory"]["url"].as_str(),
        Some("http://127.0.0.1:49374/mcp")
    );
    assert!(
        claude_val["mcpServers"]["ai-memory"]["headers"]["X-API-Key"]
            .as_str()
            .unwrap()
            .contains("[REDACTED:")
    );
    assert!(
        claude_val["mcpServers"]["ai-memory"]["headers"]["Authorization"]
            .as_str()
            .unwrap()
            .contains("[REDACTED:")
    );

    // Verify Cursor JSON parses cleanly.
    let restored_cursor = fs::read_to_string(restore_home.path().join(".cursor/mcp.json")).unwrap();
    let cursor_val: serde_json::Value = serde_json::from_str(&restored_cursor)
        .unwrap_or_else(|e| panic!("restored Cursor JSON is invalid: {e}\n{restored_cursor}"));
    assert_eq!(
        cursor_val["mcpServers"]["remote"]["command"].as_str(),
        Some("npx")
    );
    assert_eq!(
        cursor_val["mcpServers"]["remote"]["env"]["LOG_LEVEL"].as_str(),
        Some("info")
    );
    assert!(
        cursor_val["mcpServers"]["remote"]["env"]["OPENAI_API_KEY"]
            .as_str()
            .unwrap()
            .contains("[REDACTED:")
    );

    // Verify Codex mcp.json parses cleanly and redacts bare 32+ char `token`.
    let restored_codex_json =
        fs::read_to_string(restore_home.path().join(".codex/mcp.json")).unwrap();
    let codex_json_val: serde_json::Value = serde_json::from_str(&restored_codex_json)
        .unwrap_or_else(|e| panic!("restored Codex JSON is invalid: {e}\n{restored_codex_json}"));
    assert_eq!(
        codex_json_val["mcpServers"]["vault"]["url"].as_str(),
        Some("https://vault.example/mcp")
    );
    assert!(
        codex_json_val["mcpServers"]["vault"]["token"]
            .as_str()
            .unwrap()
            .contains("[REDACTED:")
    );

    // Verify OpenCode JSONC parses cleanly and redacts values + comments.
    let restored_opencode =
        fs::read_to_string(restore_home.path().join(".config/opencode/opencode.jsonc")).unwrap();
    let opencode_ast = jsonc_parser::parse_to_ast(
        &restored_opencode,
        &jsonc_parser::CollectOptions::default(),
        &jsonc_parser::ParseOptions::default(),
    )
    .unwrap_or_else(|e| panic!("restored OpenCode JSONC is invalid: {e}\n{restored_opencode}"));
    let opencode_val: serde_json::Value = opencode_ast
        .value
        .map_or(serde_json::Value::Null, Into::into);
    assert_eq!(
        opencode_val["mcp"]["ai-memory"]["url"].as_str(),
        Some("http://127.0.0.1:49374/mcp")
    );
    assert!(
        opencode_val["mcp"]["ai-memory"]["headers"]["X-API-Key"]
            .as_str()
            .unwrap()
            .contains("[REDACTED:")
    );
    assert!(!restored_opencode.contains(jsonc_comment_secret));
    assert!(!restored_opencode.contains(jsonc_block_secret));
}

#[test]
fn backup_agents_include_secrets_and_malformed_config_fallback() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();

    let secret = "fixture-only-abcdef00112233445566778899";

    // Valid Codex TOML for --include-secrets control
    let codex_toml = home.path().join(".codex/config.toml");
    fs::create_dir_all(codex_toml.parent().unwrap()).unwrap();
    let raw_codex = format!("[mcp_servers.ai-memory.http_headers]\nX-API-Key = \"{secret}\"\n");
    fs::write(&codex_toml, &raw_codex).unwrap();

    // Malformed Grok TOML + malformed Claude JSON on disk
    let grok_toml = home.path().join(".grok/config.toml");
    fs::create_dir_all(grok_toml.parent().unwrap()).unwrap();
    fs::write(&grok_toml, format!("broken = [\napi_key = \"{secret}\"\n")).unwrap();

    let claude_json = home.path().join(".claude/settings.json");
    fs::create_dir_all(claude_json.parent().unwrap()).unwrap();
    fs::write(
        &claude_json,
        format!("{{\"broken\": , \"OPENAI_API_KEY\": \"{secret}\"}}"),
    )
    .unwrap();

    // 1. Default sanitized backup: malformed files must still succeed and redact secrets.
    let sanitized_tar = project.path().join("malformed-sanitized.tar.gz");
    let sanitized = command_with_env(home.path(), project.path())
        .args(["backup-agents", "-o", sanitized_tar.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        sanitized.status.success(),
        "backup-agents failed on malformed configs: {}",
        String::from_utf8_lossy(&sanitized.stderr)
    );
    for (entry_path, bytes) in read_archive_entries_bytes(&sanitized_tar) {
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains(secret),
            "raw secret leaked into malformed fallback entry {entry_path}"
        );
    }

    // 2. --include-secrets control: raw bytes preserved verbatim.
    let raw_tar = project.path().join("include-secrets.tar.gz");
    let raw = command_with_env(home.path(), project.path())
        .args([
            "backup-agents",
            "-o",
            raw_tar.to_str().unwrap(),
            "--include-secrets",
        ])
        .output()
        .unwrap();
    assert!(raw.status.success());

    let restore_home = tempfile::tempdir().unwrap();
    let restore_project = tempfile::tempdir().unwrap();
    let restore = command_with_env(restore_home.path(), restore_project.path())
        .args(["restore-agents", "-i", raw_tar.to_str().unwrap(), "--apply"])
        .output()
        .unwrap();
    assert!(restore.status.success());
    assert_eq!(
        fs::read_to_string(restore_home.path().join(".codex/config.toml")).unwrap(),
        raw_codex
    );
}

/// The documented matrix and `discover_assets` drifted twice: OpenCode global
/// skills (#2469) and Gemini CLI project skills (#2472) were listed in
/// `docs/design-backup-agent-assets.md` but never collected. Every root the
/// matrix names must survive a real `backup-agents` and `restore-agents`.
#[test]
fn every_documented_skill_root_survives_a_backup_and_restore() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let agents = "claude,codex,antigravity,gemini,qwen,qoder,mcode,opencode,devin,grok,kimi-code,kiro-cli,copilot-cli";

    // Section "2. Target Matrix by Agent Harness", Skills column: the
    // (scope, root, file name) every supported harness documents.
    let documented = [
        ("global", ".claude/skills", "SKILL.md"),
        ("global", ".agents/skills", "SKILL.md"),
        ("global", ".codex/skills", "SKILL.md"),
        ("global", ".gemini/config/skills", "SKILL.md"),
        ("global", ".gemini/antigravity-cli/skills", "SKILL.md"),
        ("global", ".gemini/skills", "SKILL.md"),
        ("global", ".qwen/skills", "SKILL.md"),
        ("global", ".config/opencode/skills", "SKILL.md"),
        ("global", ".config/devin/skills", "SKILL.md"),
        ("global", ".grok/skills", "SKILL.md"),
        ("global", ".kimi-code/skills", "SKILL.md"),
        ("global", ".copilot/skills", "SKILL.md"),
        ("global", ".kiro/agents", "example.json"),
        ("project", ".claude/skills", "SKILL.md"),
        ("project", ".agents/skills", "SKILL.md"),
        ("project", ".gemini/skills", "SKILL.md"),
        ("project", ".github/skills", "SKILL.md"),
        ("project", ".devin/skills", "SKILL.md"),
        ("project", ".grok/skills", "SKILL.md"),
    ];

    let body_for = |root: &str, file_name: &str| {
        if file_name != "SKILL.md" {
            return "{}".to_string();
        }

        format!("# parity {root}")
    };
    let asset_path = |base: &Path, root: &str, file_name: &str| {
        // Devin's user config lives in %APPDATA%\devin on Windows, which
        // `command_with_env` points at home/AppData/Roaming.
        let root = if cfg!(windows) && root == ".config/devin/skills" {
            "AppData/Roaming/devin/skills"
        } else {
            root
        };
        let dir = base.join(root);
        if file_name != "SKILL.md" {
            return dir.join(file_name);
        }

        dir.join("example").join(file_name)
    };

    for (scope, root, file_name) in documented {
        let base = match scope {
            "global" => home.path(),
            _ => project.path(),
        };
        let path = asset_path(base, root, file_name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body_for(root, file_name)).unwrap();
    }

    let archive = project.path().join("documented-skills.tar.gz");
    let backup = command_with_env(home.path(), project.path())
        .args(backup_agents_args(&archive, agents))
        .output()
        .unwrap();
    assert_success(&backup, "backup");

    let restored_home = tempfile::tempdir().unwrap();
    let restored_project = tempfile::tempdir().unwrap();
    let restore = command_with_env(restored_home.path(), restored_project.path())
        .args(restore_agents_args(&archive, agents))
        .output()
        .unwrap();
    assert_success(&restore, "restore");

    for (scope, root, file_name) in documented {
        let base = match scope {
            "global" => restored_home.path(),
            _ => restored_project.path(),
        };
        let path = asset_path(base, root, file_name);
        assert!(
            path.exists(),
            "documented root {root} ({scope}) did not survive the round trip"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            body_for(root, file_name).into_bytes(),
            "documented root {root} ({scope}) did not survive the round trip"
        );
    }

    // Keep the table above honest: every root tested here must still appear in
    // the design doc, so a renamed or removed matrix entry surfaces here.
    let doc = include_str!("../../../../docs/design-backup-agent-assets.md");
    for (_, root, _) in documented {
        assert!(
            doc.contains(root),
            "documented root {root} is missing from docs/design-backup-agent-assets.md"
        );
    }
}
