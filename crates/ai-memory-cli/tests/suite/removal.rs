//! End-to-end: add hooks into a temp HOME, then remove them, and
//! assert the file round-trips (our entries gone, third-party intact).

use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use ai_memory_core::routing_skills::{MANAGED_MARKER, MANAGED_SKILLS};

static CLI_TEST_LOCK: Mutex<()> = Mutex::new(());

fn cli_test_lock() -> MutexGuard<'static, ()> {
    CLI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ai-memory")
}

fn command_with_home(home: &Path) -> Command {
    let mut command = Command::new(bin());
    let config_home = home.join(".config");
    let data_home = home.join(".local/share");
    let app_data = home.join("AppData/Roaming");
    let local_app_data = home.join("AppData/Local");
    for dir in [&config_home, &data_home, &app_data, &local_app_data] {
        std::fs::create_dir_all(dir).unwrap();
    }
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", config_home)
        .env("XDG_DATA_HOME", data_home)
        .env("APPDATA", app_data)
        .env("LOCALAPPDATA", local_app_data)
        .env("AI_MEMORY_HOME", home)
        .env("AI_MEMORY_DATA_DIR", home.join(".ai-memory-data"))
        .env("AI_MEMORY_EMBEDDING_PROVIDER", "none")
        // libgit2 on Windows finds the home through HOMEDRIVE + HOMEPATH before
        // HOME, so the host's global git excludes (Claude Code adds
        // `**/.claude/settings.local.json` there) would leak into the
        // project-scope ignore check.
        .env_remove("HOMEDRIVE")
        .env_remove("HOMEPATH")
        .env_remove("AI_MEMORY_SERVER_URL")
        .env_remove("AI_MEMORY_AUTH_TOKEN")
        // A host-level KIMI_CODE_HOME would pull uninstall's kimi-code
        // config sweep out of the sandbox; tests opt back in explicitly.
        .env_remove("KIMI_CODE_HOME")
        // The same isolation is required for Kiro's relocatable config root.
        .env_remove("KIRO_HOME")
        // Keep Claude installer/removal tests inside their temp HOME unless a
        // test explicitly opts into a relocated config root.
        .env_remove("CLAUDE_CONFIG_DIR")
        // Codex's hooks.json and MCP config.toml both follow CODEX_HOME, and
        // uninstall also resolves Grok, Pi and OMP targets from their own
        // variables, so none of them may point outside the sandbox.
        .env_remove("CODEX_HOME")
        .env_remove("GROK_HOME")
        .env_remove("JUNIE_HOME")
        .env_remove("PI_CODING_AGENT_DIR")
        .env_remove("OMP_PROFILE")
        .env_remove("PI_PROFILE")
        .env_remove("PI_CONFIG_DIR")
        .env_remove("MINIMAX_DATA_DIR")
        .env_remove("ATOMCODE_HOME");
    // uninstall also cleans its working directory: the CLAUDE.md / AGENTS.md
    // routing block, project hooks and skills. Start in an empty directory in
    // the sandbox so a run from the workspace root cannot strip the checkout's
    // own AGENTS.md; tests that need a project still set `current_dir`.
    let cwd = home.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    command.current_dir(cwd);
    command
}

fn normalize_path_text(value: impl AsRef<str>) -> String {
    value
        .as_ref()
        .replace('\\', "/")
        .replace("//?/UNC/", "//")
        .replace("//?/", "")
}

fn run_uninstall(project: &Path, home: &Path, args: &[&str]) -> std::process::Output {
    command_with_home(home)
        .args(args)
        .current_dir(project)
        .output()
        .unwrap()
}

fn write_file(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn managed_skill_content() -> String {
    format!(
        "---\nname: test\n---\n{}\nmanaged test skill\n",
        MANAGED_MARKER
    )
}

#[test]
fn install_then_uninstall_round_trip_claude_hooks() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let claude = home.path().join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    // Pre-seed a third-party hook we must NOT touch.
    std::fs::write(
        claude.join("settings.json"),
        r#"{"hooks":{"Notification":[{"matcher":"","hooks":[{"type":"command","command":"/usr/bin/n.sh"}]}]}}"#,
    )
    .unwrap();

    // Install ai-memory hooks for Claude Code.
    let status = command_with_home(home.path())
        .args(["install-hooks", "--agent", "claude-code", "--apply"])
        .status()
        .unwrap();
    assert!(status.success(), "install-hooks failed");

    // Uninstall (hooks only) and verify.
    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(claude.join("settings.json")).unwrap())
            .unwrap();
    // Third-party hook survived.
    assert!(after["hooks"]["Notification"].is_array());
    // None of our events remain.
    for ours in [
        "SessionStart",
        "SessionEnd",
        "PreToolUse",
        "PostToolUse",
        "Stop",
        "PreCompact",
        "UserPromptSubmit",
    ] {
        assert!(
            after["hooks"].get(ours).is_none(),
            "{ours} should be removed"
        );
    }
}

/// `--scope project` writes the checkout's gitignored
/// `.claude/settings.local.json` (at the git root from any subdirectory; in
/// the launch directory on Windows) and leaves the user-level file alone, and
/// keeps its backup out of the checkout. `uninstall` from inside the checkout
/// sweeps exactly our entries; from anywhere else it leaves the file untouched.
#[test]
fn project_scope_install_then_uninstall_round_trip_claude_hooks() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(project.path())
        .status()
        .unwrap();
    assert!(status.success(), "git init failed");
    let sub = project.path().join("crates").join("x");
    std::fs::create_dir_all(&sub).unwrap();
    // Claude Code reads the launch directory on Windows, the git root elsewhere.
    let local = if cfg!(windows) {
        sub.as_path()
    } else {
        project.path()
    }
    .join(".claude")
    .join("settings.local.json");
    // Pre-seed a third-party hook we must NOT touch.
    write_file(
        &local,
        r#"{"hooks":{"Notification":[{"matcher":"","hooks":[{"type":"command","command":"/usr/bin/n.sh"}]}]}}"#,
    );
    let install = |cwd: &Path| {
        command_with_home(home.path())
            .args([
                "install-hooks",
                "--agent",
                "claude-code",
                "--scope",
                "project",
                "--apply",
            ])
            .current_dir(cwd)
            .output()
            .unwrap()
    };

    let output = install(&sub);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "install-hooks failed: {stderr}");
    assert!(
        stderr.contains("is not ignored by git"),
        "no ignore rule exists yet, so the installer must warn: {stderr}"
    );
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&local).unwrap()).unwrap();
    assert!(
        after["hooks"]["Notification"].is_array(),
        "third-party hook must survive"
    );
    assert!(
        after["hooks"]["SessionStart"].is_array(),
        "our hooks must land in the project file: {after}"
    );
    assert!(
        !home.path().join(".claude").join("settings.json").exists(),
        "project scope must not touch the user-level settings"
    );
    // The pre-seeded file was updated, so a backup exists, and it must sit
    // under the data dir: Claude Code's ignore rule does not cover a sibling
    // `.bak-<ts>`, which would carry the hook commands into `git status`.
    let backups = home
        .path()
        .join(".ai-memory-data")
        .join("backups")
        .join("claude-settings-local");
    let no_backup_in_checkout = |when: &str| {
        let leaked: Vec<_> = std::fs::read_dir(local.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".bak-"))
            .collect();
        assert!(
            leaked.is_empty(),
            "{when}: backup left in the checkout: {leaked:?}"
        );
    };
    no_backup_in_checkout("install");
    let saved: Vec<_> = std::fs::read_dir(&backups).unwrap().flatten().collect();
    assert_eq!(saved.len(), 1, "one backup under {}", backups.display());
    assert!(
        std::fs::read_to_string(saved[0].path())
            .unwrap()
            .contains("/usr/bin/n.sh"),
        "the backup holds the prior file"
    );

    // With an ignore rule in place the warning goes away.
    write_file(
        &project.path().join(".gitignore"),
        "**/.claude/settings.local.json\n",
    );
    let output = install(&sub);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "re-apply failed: {stderr}");
    assert!(!stderr.contains("is not ignored by git"), "{stderr}");

    // Uninstall from an unrelated directory never reaches into this checkout.
    let elsewhere = tempfile::tempdir().unwrap();
    let output = run_uninstall(
        elsewhere.path(),
        home.path(),
        &["uninstall", "--apply", "--only", "hooks", "--yes"],
    );
    assert!(
        output.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let untouched: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&local).unwrap()).unwrap();
    assert!(
        untouched["hooks"]["SessionStart"].is_array(),
        "uninstall elsewhere must leave the project file alone"
    );

    // From inside the checkout (any subdirectory) it sweeps exactly our entries.
    let output = run_uninstall(
        &sub,
        home.path(),
        &["uninstall", "--apply", "--only", "hooks", "--yes"],
    );
    assert!(
        output.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    no_backup_in_checkout("uninstall");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("used `install-hooks --scope project`"),
        "uninstall must point at the checkouts it cannot reach"
    );
    let swept: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&local).unwrap()).unwrap();
    assert!(
        swept["hooks"]["Notification"].is_array(),
        "third-party hook must survive uninstall"
    );
    for ours in [
        "SessionStart",
        "SessionEnd",
        "PreToolUse",
        "PostToolUse",
        "Stop",
        "PreCompact",
        "UserPromptSubmit",
    ] {
        assert!(
            swept["hooks"].get(ours).is_none(),
            "{ours} should be removed: {swept}"
        );
    }
}

/// A checkout can ship `.claude/settings.local.json` as a symlink. Neither
/// `install-hooks --scope project --apply` nor `uninstall` may rewrite the
/// file it names: the install refuses and the uninstall skips it with a
/// warning, leaving both the link and its target untouched.
#[cfg(unix)]
#[test]
fn project_scope_claude_hooks_refuse_and_skip_a_symlinked_settings_file() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    // Outside any checkout, or the project scope resolves the enclosing one.
    let project = ai_memory_test_support::tempdir_outside_any_checkout();
    let victim = home.path().join(".claude").join("settings.json");
    write_file(&victim, "{\"model\":\"keep-me\"}");
    let local = project.path().join(".claude").join("settings.local.json");
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    symlink(&victim, &local).unwrap();
    symlinked_project_claude_settings_refused_on_install_and_skipped_on_uninstall(
        home.path(),
        project.path(),
        &local,
        &victim,
    );
}

/// The same with the repository shipping `.claude` as a linked directory (a
/// Unix symlink, or a Windows junction, which an ordinary Windows account can
/// create): the settings file under it is an ordinary file, so only the
/// directory-link check catches it. Also covers the Windows path, where the
/// file-level symlink test above is compiled out.
#[test]
fn project_scope_claude_hooks_refuse_and_skip_a_linked_claude_directory() {
    let home = tempfile::tempdir().unwrap();
    // Outside any checkout, or the project scope resolves the enclosing one.
    let project = ai_memory_test_support::tempdir_outside_any_checkout();
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("settings.local.json");
    write_file(&victim, "{\"model\":\"keep-me\"}");
    let claude_dir = project.path().join(".claude");
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), &claude_dir).unwrap();
    #[cfg(windows)]
    {
        // A symlink needs a privilege an ordinary account lacks; fall back
        // to a junction, which Rust reports as a symlink too.
        if let Err(error) = std::os::windows::fs::symlink_dir(outside.path(), &claude_dir) {
            assert_eq!(
                error.raw_os_error(),
                Some(1314),
                "failed to create test directory link: {error}"
            );
            let status = Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(&claude_dir)
                .arg(outside.path())
                .status()
                .expect("running mklink /J");
            assert!(status.success(), "mklink /J failed: {status}");
        }
    }
    symlinked_project_claude_settings_refused_on_install_and_skipped_on_uninstall(
        home.path(),
        project.path(),
        &claude_dir.join("settings.local.json"),
        &victim,
    );
}

fn symlinked_project_claude_settings_refused_on_install_and_skipped_on_uninstall(
    home: &Path,
    project: &Path,
    local: &Path,
    victim: &Path,
) {
    let _guard = cli_test_lock();
    let install = command_with_home(home)
        .args([
            "install-hooks",
            "--agent",
            "claude-code",
            "--scope",
            "project",
            "--apply",
        ])
        .current_dir(project)
        .output()
        .unwrap();
    assert!(
        !install.status.success(),
        "a symlinked project-scope settings file must be refused: {install:?}"
    );
    assert!(
        String::from_utf8_lossy(&install.stderr)
            .contains("refusing to replace symlinked Claude Code settings"),
        "{install:?}"
    );
    assert!(
        std::fs::symlink_metadata(local.parent().unwrap())
            .unwrap()
            .file_type()
            .is_symlink()
            || std::fs::symlink_metadata(local)
                .unwrap()
                .file_type()
                .is_symlink(),
        "the link must survive the refusal"
    );
    assert_eq!(
        std::fs::read_to_string(victim).unwrap(),
        "{\"model\":\"keep-me\"}"
    );

    let uninstall = run_uninstall(
        project,
        home,
        &["uninstall", "--apply", "--only", "hooks", "--yes"],
    );
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    assert!(
        String::from_utf8_lossy(&uninstall.stderr)
            .contains("skipping symlinked Claude Code settings"),
        "{uninstall:?}"
    );
    assert_eq!(
        std::fs::read_to_string(victim).unwrap(),
        "{\"model\":\"keep-me\"}"
    );
    assert!(
        std::fs::symlink_metadata(local.parent().unwrap())
            .unwrap()
            .file_type()
            .is_symlink()
            || std::fs::symlink_metadata(local)
                .unwrap()
                .file_type()
                .is_symlink(),
        "the link must survive uninstall"
    );
}

/// A print-only preview of a project-scoped install must not hand the operator
/// a bearer to paste into the checkout, and since GHSA-6pmr-q79m-87vp item 1
/// the user-level preview masks its inline bearer too (it used to embed it
/// verbatim), so the live token is never left in the terminal scrollback.
#[test]
fn project_scope_preview_withholds_the_bearer_token() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let preview = |scope: &str| {
        let output = command_with_home(home.path())
            .args([
                "install-hooks",
                "--agent",
                "claude-code",
                "--scope",
                scope,
                "--auth-token",
                "SEKRIT-PREVIEW",
            ])
            .current_dir(project.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "preview failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    let project_scoped = preview("project");
    assert!(
        !project_scoped.contains("SEKRIT-PREVIEW"),
        "the project preview must not embed the bearer: {project_scoped}"
    );
    assert!(project_scoped.contains("NOT embedded"), "{project_scoped}");

    let global = preview("global");
    assert!(
        !global.contains("SEKRIT-PREVIEW"),
        "the user-level preview must not embed the raw bearer (GHSA-6pmr item 1): {global}"
    );
    assert!(
        global.contains("[REDACTED]"),
        "the user-level preview masks the bearer: {global}"
    );
    assert!(
        !home.path().join(".claude").exists() && !project.path().join(".claude").exists(),
        "a preview writes nothing"
    );
}

#[test]
fn relocated_claude_uninstall_sweeps_active_and_legacy_installs() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let relocated = home.path().join("claude-work");

    let run = |relocate: bool, args: &[&str]| {
        let mut command = command_with_home(home.path());
        if relocate {
            command.env("CLAUDE_CONFIG_DIR", &relocated);
        }
        command
            .args(args)
            .current_dir(project.path())
            .output()
            .unwrap()
    };

    for relocate in [false, true] {
        for args in [
            &["install-hooks", "--agent", "claude-code", "--apply"][..],
            &["install-mcp", "--client", "claude-code", "--apply"][..],
            &[
                "install-skills",
                "--agent",
                "claude-code",
                "--scope",
                "global",
            ][..],
        ] {
            let output = run(relocate, args);
            assert!(
                output.status.success(),
                "install failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    let legacy_settings = home.path().join(".claude/settings.json");
    let legacy_mcp = home.path().join(".claude.json");
    let legacy_skills = home.path().join(".claude/skills");
    let relocated_settings = relocated.join("settings.json");
    let relocated_mcp = relocated.join(".claude.json");
    let relocated_skills = relocated.join("skills");
    for path in [
        &legacy_settings,
        &legacy_mcp,
        &relocated_settings,
        &relocated_mcp,
    ] {
        assert!(path.exists(), "installer did not create {}", path.display());
    }
    for root in [&legacy_skills, &relocated_skills] {
        assert!(
            root.join(MANAGED_SKILLS[0].relative_path).exists(),
            "installer did not create managed skills under {}",
            root.display()
        );
    }

    let output = run(true, &["uninstall", "--apply", "--yes"]);
    assert!(
        output.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    for path in [&legacy_settings, &relocated_settings] {
        let content = std::fs::read_to_string(path).unwrap();
        assert!(
            !content.contains("AI_MEMORY_HOOK_URL"),
            "Claude hooks survived in {}",
            path.display()
        );
    }
    for path in [&legacy_mcp, &relocated_mcp] {
        let content = std::fs::read_to_string(path).unwrap();
        let config: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert!(
            config["mcpServers"].get("ai-memory").is_none(),
            "Claude MCP entry survived in {}: {content}",
            path.display(),
        );
    }
    for root in [&legacy_skills, &relocated_skills] {
        for skill in MANAGED_SKILLS {
            assert!(
                !root.join(skill.relative_path).exists(),
                "managed skill survived under {}",
                root.display()
            );
        }
    }
}

/// Older installs wrote the Codex MCP entry to `~/.codex/config.toml` even with
/// `CODEX_HOME` set. A relocated install now lands in `$CODEX_HOME/config.toml`,
/// and uninstall sweeps both.
#[test]
fn relocated_codex_uninstall_sweeps_active_and_legacy_mcp() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let relocated = home.path().join("codex-work");
    std::fs::create_dir_all(&relocated).unwrap();

    let run = |relocate: bool, args: &[&str]| {
        let mut command = command_with_home(home.path());
        if relocate {
            command.env("CODEX_HOME", &relocated);
        }
        command
            .args(args)
            .current_dir(project.path())
            .output()
            .unwrap()
    };

    for relocate in [false, true] {
        let output = run(relocate, &["install-mcp", "--client", "codex", "--apply"]);
        assert!(
            output.status.success(),
            "install failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let legacy = home.path().join(".codex/config.toml");
    let active = relocated.join("config.toml");
    for path in [&legacy, &active] {
        let content = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("installer did not create {}: {error}", path.display()));
        assert!(
            content.contains("ai-memory"),
            "Codex MCP entry missing in {}: {content}",
            path.display()
        );
    }

    let output = run(true, &["uninstall", "--only", "mcp", "--apply", "--yes"]);
    assert!(
        output.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for path in [&legacy, &active] {
        let content = std::fs::read_to_string(path).unwrap();
        assert!(
            !content.contains("ai-memory"),
            "Codex MCP entry survived in {}: {content}",
            path.display()
        );
    }
}

/// `PI_CONFIG_DIR` renames OMP's `~/.omp` root for the extension and
/// `mcp.json` (an XDG data dir moves only sessions), and uninstall also sweeps
/// the `~/.omp` locations earlier releases wrote whatever the variable said.
#[test]
fn omp_install_and_uninstall_follow_pi_config_dir() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let xdg_omp = home.path().join(".local/share/omp");
    std::fs::create_dir_all(&xdg_omp).unwrap();
    let run = |args: &[&str]| {
        let output = command_with_home(home.path())
            .env("PI_CONFIG_DIR", ".omp-alt")
            .args(args)
            .current_dir(project.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&["install-mcp", "--client", "omp", "--apply"]);
    run(&[
        "install-hooks",
        "--agent",
        "omp",
        "--apply",
        "--server-url",
        "http://127.0.0.1:49374",
    ]);
    let renamed = home.path().join(".omp-alt/agent");
    let mcp = renamed.join("mcp.json");
    let extension = renamed.join("extensions/ai-memory-omp.ts");
    assert!(std::fs::read_to_string(&mcp).is_ok_and(|s| s.contains("ai-memory")));
    assert!(extension.exists(), "{}", extension.display());
    assert!(
        std::fs::read_dir(&xdg_omp).unwrap().next().is_none(),
        "XDG never receives the extension or mcp.json"
    );
    assert!(!home.path().join(".omp").exists());

    // What an earlier release left under ~/.omp, which ignored PI_CONFIG_DIR.
    let generated = "// Auto-generated by `ai-memory install-hooks --agent omp --apply`.\nconst AGENT = \"omp\";\n";
    let legacy = [
        home.path().join(".omp/agent/extensions/ai-memory-omp.ts"),
        home.path()
            .join(".omp/profiles/work/agent/extensions/ai-memory-omp.ts"),
    ];
    for path in &legacy {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, generated).unwrap();
    }

    run(&[
        "uninstall",
        "--only",
        "hooks",
        "--profile",
        "work",
        "--apply",
        "--yes",
    ]);
    run(&["uninstall", "--only", "mcp", "--apply", "--yes"]);
    for path in legacy.iter().chain([&extension]) {
        assert!(
            !path.exists(),
            "OMP extension survived at {}",
            path.display()
        );
    }
    assert!(!std::fs::read_to_string(&mcp).unwrap().contains("ai-memory"));
}

#[test]
fn uninstall_apply_is_idempotent() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let claude = home.path().join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    std::fs::write(
        claude.join("settings.json"),
        r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"AI_MEMORY_HOOK_URL=http://h /x/stop.sh"}]}]}}"#,
    )
    .unwrap();

    let run = || {
        command_with_home(home.path())
            .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
            .status()
            .unwrap()
    };

    assert!(run().success(), "first uninstall");
    // Count backups after first run.
    let count_baks = || {
        std::fs::read_dir(&claude)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".bak-"))
            .count()
    };
    let after_first = count_baks();
    assert!(run().success(), "second uninstall (idempotent)");
    assert_eq!(
        count_baks(),
        after_first,
        "second run must not create a new backup"
    );
}

#[test]
fn only_hooks_preserves_mcp_in_same_file() {
    let _guard = cli_test_lock();
    // Gemini-style: hooks + mcpServers in one settings.json.
    let home = tempfile::tempdir().unwrap();
    let gem = home.path().join(".gemini");
    std::fs::create_dir_all(&gem).unwrap();
    std::fs::write(
        gem.join("settings.json"),
        r#"{"hooks":{"SessionStart":[{"matcher":"","hooks":[{"type":"command","command":"AI_MEMORY_HOOK_URL=http://h /x/session-start.sh"}]}]},"mcpServers":{"ai-memory":{"httpUrl":"http://127.0.0.1:49374/mcp"}}}"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success());

    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(gem.join("settings.json")).unwrap()).unwrap();
    // Hooks removed...
    assert!(
        v["hooks"].get("SessionStart").is_none(),
        "hook should be removed"
    );
    // ...but the MCP entry must SURVIVE because --only hooks.
    assert!(
        v["mcpServers"].get("ai-memory").is_some(),
        "--only hooks must NOT touch mcpServers"
    );
}

/// install-hooks wires Gemini CLI's BeforeAgent and AfterAgent beside a hook
/// of the user's own, and uninstall takes ours out of both and leaves theirs.
#[test]
fn gemini_round_trip_wires_and_removes_before_and_after_agent() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let settings = home.path().join(".gemini/settings.json");
    write_file(
        &settings,
        r#"{"mcpServers":{"other":{"httpUrl":"https://other.example/mcp"}},"hooks":{"BeforeAgent":[{"matcher":"","hooks":[{"type":"command","command":"/usr/local/bin/prompt-guard.sh"}]}]}}"#,
    );

    let install = command_with_home(home.path())
        .args(["install-hooks", "--agent", "gemini-cli", "--apply"])
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "install-hooks failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let wired: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    let before = wired["hooks"]["BeforeAgent"].as_array().unwrap();
    assert_eq!(before.len(), 2, "{wired}");
    let prompt = before[1]["hooks"][0]["command"].as_str().unwrap();
    assert!(
        prompt.contains("--event user-prompt-submit") && prompt.contains("--agent gemini-cli"),
        "{wired}"
    );
    let stop = wired["hooks"]["AfterAgent"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(
        stop.contains("--event stop") && stop.contains("--agent gemini-cli"),
        "{wired}"
    );

    let uninstall = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .output()
        .unwrap();
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    let unwired = std::fs::read_to_string(&settings).unwrap();
    assert!(!unwired.contains("--agent gemini-cli"), "{unwired}");
    let unwired: serde_json::Value = serde_json::from_str(&unwired).unwrap();
    assert_eq!(
        unwired["hooks"]["BeforeAgent"][0]["hooks"][0]["command"],
        "/usr/local/bin/prompt-guard.sh"
    );
    assert_eq!(
        unwired["mcpServers"]["other"]["httpUrl"],
        "https://other.example/mcp"
    );
}

#[test]
fn uninstall_preserves_user_opencode_plugin_at_ai_memory_path() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let plugins = home.path().join(".config/opencode/plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let plugin = plugins.join("ai-memory.ts");
    let original = "// user-owned plugin that happens to use this filename\nexport default {};\n";
    std::fs::write(&plugin, original).unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    assert_eq!(std::fs::read_to_string(&plugin).unwrap(), original);
}

#[test]
fn uninstall_deletes_generated_opencode_plugin_only() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let plugins = home.path().join(".config/opencode/plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let plugin = plugins.join("ai-memory.ts");
    std::fs::write(
        &plugin,
        "// Auto-generated by `ai-memory install-hooks --agent opencode --apply`.\nconst AGENT = \"open-code\";\n",
    )
    .unwrap();
    let sibling = plugins.join("other.ts");
    std::fs::write(&sibling, "keep me\n").unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    assert!(!plugin.exists(), "generated plugin should be deleted");
    assert!(sibling.exists(), "unrelated plugin must be preserved");
}

#[test]
fn uninstall_omp_extension_deletes_only_generated_file() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let extensions = home.path().join(".omp/agent/extensions");
    std::fs::create_dir_all(&extensions).unwrap();
    let extension = extensions.join("ai-memory-omp.ts");
    let user_content = "// user-owned extension that happens to use this filename\n";
    std::fs::write(&extension, user_content).unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");
    assert_eq!(std::fs::read_to_string(&extension).unwrap(), user_content);

    std::fs::write(
        &extension,
        "// Auto-generated by `ai-memory install-hooks --agent omp --apply`.\nconst AGENT = \"omp\";\n",
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");
    assert!(!extension.exists(), "generated extension should be deleted");
}

/// A named OMP profile owns its agent dir, extension and `mcp.json` alike.
/// Uninstall sweeps it, the default profile's dir (where earlier releases put
/// the extension whenever `PI_CODING_AGENT_DIR` was set) and `~/.omp/agent`
/// (where `install-mcp` always wrote the MCP entry).
#[test]
fn profiled_omp_uninstall_sweeps_profile_default_and_legacy() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let pcad = home.path().join("pi-family");

    let run = |env: &[(&str, &Path)], args: &[&str]| {
        let mut command = command_with_home(home.path());
        for (name, value) in env {
            command.env(name, value);
        }
        let output = command
            .args(args)
            .current_dir(project.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let work = Path::new("work");
    let install_hooks = [
        "install-hooks",
        "--agent",
        "omp",
        "--apply",
        "--server-url",
        "http://127.0.0.1:49374",
    ];
    let install_mcp = ["install-mcp", "--client", "omp", "--apply"];
    run(&[], &install_mcp);
    run(&[("OMP_PROFILE", work)], &install_mcp);
    run(&[("OMP_PROFILE", work)], &install_hooks);
    run(&[("PI_CODING_AGENT_DIR", &pcad)], &install_hooks);

    let profile = home.path().join(".omp/profiles/work/agent");
    let legacy = home.path().join(".omp/agent");
    let installed = [
        legacy.join("mcp.json"),
        profile.join("mcp.json"),
        profile.join("extensions/ai-memory-omp.ts"),
        pcad.join("extensions/ai-memory-omp.ts"),
    ];
    for path in &installed {
        let content = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("installer did not create {}: {error}", path.display()));
        assert!(content.contains("ai-memory"), "{}", path.display());
    }

    let env: &[(&str, &Path)] = &[("OMP_PROFILE", work), ("PI_CODING_AGENT_DIR", &pcad)];
    run(env, &["uninstall", "--only", "hooks", "--apply", "--yes"]);
    run(env, &["uninstall", "--only", "mcp", "--apply", "--yes"]);
    for path in &installed[..2] {
        let content = std::fs::read_to_string(path).unwrap();
        assert!(
            !content.contains("ai-memory"),
            "OMP MCP entry survived in {}: {content}",
            path.display()
        );
    }
    for path in &installed[2..] {
        assert!(
            !path.exists(),
            "OMP extension survived at {}",
            path.display()
        );
    }
}

/// A profile name OMP refuses must not abort the cleanup of every other
/// agent: uninstall warns, skips that profile and sweeps the rest.
#[test]
fn uninstall_survives_an_invalid_omp_profile() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let claude = home.path().join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    let settings = claude.join("settings.json");
    std::fs::write(
        &settings,
        r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"AI_MEMORY_HOOK_URL=http://h /x/stop.sh"}]}]}}"#,
    )
    .unwrap();
    let extensions = home.path().join(".omp/agent/extensions");
    std::fs::create_dir_all(&extensions).unwrap();
    let extension = extensions.join("ai-memory-omp.ts");
    std::fs::write(
        &extension,
        "// Auto-generated by `ai-memory install-hooks --agent omp --apply`.\nconst AGENT = \"omp\";\n",
    )
    .unwrap();

    let output = command_with_home(home.path())
        .env("OMP_PROFILE", "Work")
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "uninstall failed: {stderr}");
    assert!(
        stderr.contains("skipping the active OMP profile"),
        "the invalid profile must be reported: {stderr}"
    );
    assert!(
        !std::fs::read_to_string(&settings)
            .unwrap()
            .contains("AI_MEMORY_HOOK_URL"),
        "the Claude hook must still be removed"
    );
    assert!(
        !extension.exists(),
        "the default OMP extension must be swept"
    );
}

#[test]
fn uninstall_pi_extension_deletes_only_generated_bridge_file() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let extensions = home.path().join(".pi/agent/extensions");
    std::fs::create_dir_all(&extensions).unwrap();
    let extension = extensions.join("ai-memory-pi.ts");
    let user_content = "// user-owned Pi extension\n";
    std::fs::write(&extension, user_content).unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");
    assert_eq!(std::fs::read_to_string(&extension).unwrap(), user_content);

    std::fs::write(
        &extension,
        "// Auto-generated by `ai-memory install-hooks --agent pi --apply`.\nconst AGENT = \"pi\";\npi.registerTool({ name: \"memory_status\" });\n",
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");
    assert!(
        !extension.exists(),
        "generated Pi extension should be deleted"
    );
}

#[test]
fn uninstall_preserves_user_openclaw_package_at_ai_memory_path() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join(".local/share");
    let plugin_dir = data.join("ai-memory/openclaw-plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let package = plugin_dir.join("package.json");
    let original = r#"{"name":"@ai-memory/openclaw-plugin","private":true}"#;
    std::fs::write(&package, original).unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .env("XDG_DATA_HOME", &data)
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    assert_eq!(std::fs::read_to_string(&package).unwrap(), original);
}

#[test]
fn uninstall_antigravity_hooks_preserves_user_entries() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".gemini/config");
    std::fs::create_dir_all(&config).unwrap();
    let hooks = config.join("hooks.json");
    std::fs::write(
        &hooks,
        r#"{
          "ai-memory": {
            "PreInvocation": [
              {"type":"command","command":"AI_MEMORY_HOOK_URL=http://h /x/session-start.sh"},
              {"type":"command","command":"/usr/bin/user-pre-invocation"}
            ],
            "Stop": [
              {"type":"command","command":"AI_MEMORY_HOOK_URL=http://h /x/stop.sh"}
            ]
          },
          "other-group": {
            "Stop": [{"type":"command","command":"/usr/bin/other"}]
          }
        }"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&hooks).unwrap()).unwrap();
    assert_eq!(
        after["ai-memory"]["PreInvocation"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "third-party entry in same group/event must survive"
    );
    assert!(after["ai-memory"].get("Stop").is_none());
    assert!(after.get("other-group").is_some());
}

/// WorkBuddy stores its native hooks under the `hooks` key of
/// `~/.workbuddy/settings.json` (Claude Code-shaped, no script bundle, no
/// `SessionEnd`). Installing then uninstalling withdraws every ai-memory event
/// while the user's own hook and sibling settings survive.
#[test]
fn workbuddy_install_hooks_then_uninstall_withdraws_capture_and_keeps_user_config() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let workbuddy = home.path().join(".workbuddy");
    std::fs::create_dir_all(&workbuddy).unwrap();
    // Pre-seed a third-party hook and an unrelated setting we must NOT touch.
    std::fs::write(
        workbuddy.join("settings.json"),
        r#"{"model":"workbuddy-pro","hooks":{"Notification":[{"matcher":"","hooks":[{"type":"command","command":"/usr/bin/n.sh"}]}]}}"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args(["install-hooks", "--agent", "workbuddy", "--apply"])
        .status()
        .unwrap();
    assert!(status.success(), "install-hooks failed");

    // Install populated our six events (WorkBuddy fires no SessionEnd).
    let installed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(workbuddy.join("settings.json")).unwrap())
            .unwrap();
    for ours in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PreCompact",
        "Stop",
    ] {
        assert!(
            installed["hooks"].get(ours).is_some(),
            "{ours} should be installed"
        );
    }
    assert!(
        installed["hooks"].get("SessionEnd").is_none(),
        "WorkBuddy fires no SessionEnd, so none should be installed"
    );

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(workbuddy.join("settings.json")).unwrap())
            .unwrap();
    // Sibling setting and third-party hook survived.
    assert_eq!(after["model"], "workbuddy-pro");
    assert!(after["hooks"]["Notification"].is_array());
    // None of our events remain.
    for ours in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PreCompact",
        "Stop",
    ] {
        assert!(
            after["hooks"].get(ours).is_none(),
            "{ours} should be removed"
        );
    }
}

#[test]
fn uninstall_mcp_custom_url_removes_antigravity_only_by_endpoint() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".gemini/config");
    std::fs::create_dir_all(&config).unwrap();
    let mcp = config.join("mcp_config.json");
    std::fs::write(
        &mcp,
        r#"{
          "mcpServers": {
            "ai-memory": {"serverUrl":"http://example.invalid/mcp"},
            "custom-memory": {"serverUrl":"http://lan:49374/mcp"},
            "other": {"serverUrl":"http://other/mcp"}
          }
        }"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args([
            "uninstall",
            "--apply",
            "--only",
            "mcp",
            "--mcp-url",
            "http://lan:49374/mcp",
            "--yes",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert!(after["mcpServers"].get("custom-memory").is_none());
    assert!(
        after["mcpServers"].get("ai-memory").is_some(),
        "same name with a different endpoint must survive"
    );
    assert!(after["mcpServers"].get("other").is_some());
}

#[test]
fn zcode_mcp_install_and_uninstall_round_trip_preserves_siblings() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let mcp = home.path().join(".zcode/cli/config.json");
    write_file(
        &mcp,
        r#"{"mcp":{"servers":{"other":{"type":"http","url":"https://other.example/mcp"}}}}"#,
    );

    let install = command_with_home(home.path())
        .args(["install-mcp", "--client", "zcode", "--apply"])
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let installed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert_eq!(installed["mcp"]["servers"]["ai-memory"]["type"], "http");
    assert_eq!(
        installed["mcp"]["servers"]["other"]["url"], "https://other.example/mcp",
        "install must preserve sibling servers"
    );

    let uninstall = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "mcp", "--yes"])
        .output()
        .unwrap();
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    let removed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert!(removed["mcp"]["servers"].get("ai-memory").is_none());
    assert_eq!(
        removed["mcp"]["servers"]["other"]["url"], "https://other.example/mcp",
        "uninstall must preserve sibling servers"
    );
}

/// GHSA-qmg7-f7fg-rg4x: `install-hooks --agent zcode` writes capture under
/// `hooks.events` in `~/.zcode/cli/config.json`, and `uninstall --only hooks`
/// must withdraw every ai-memory entry while the user's own hook, model and
/// hook-level settings survive. Before the fix, uninstall skipped this shape
/// entirely: it exited 0 reporting nothing to remove while all generated
/// capture hooks stayed live.
#[test]
fn zcode_install_hooks_then_uninstall_withdraws_capture_and_keeps_user_config() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".zcode/cli/config.json");
    // Seed a pre-existing third-party SessionStart hook plus hook-level
    // settings the uninstall must not touch.
    write_file(
        &config,
        r#"{
            "model": "fixture-model",
            "hooks": {
                "enabled": true,
                "maxOutputBytes": 65536,
                "events": {
                    "SessionStart": [
                        {"hooks": [{"type": "command", "command": "printf unrelated", "statusMessage": "unrelated hook"}]}
                    ],
                    "PermissionRequest": []
                }
            }
        }"#,
    );

    let install = command_with_home(home.path())
        .args(["install-hooks", "--agent", "zcode", "--apply"])
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );

    // After install our capture hooks are present.
    let count_ours = |path: &Path| -> usize {
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let events = v["hooks"]["events"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        events
            .values()
            .filter_map(|slot| slot.as_array())
            .flat_map(|groups| groups.iter())
            .filter_map(|group| group["hooks"].as_array())
            .flat_map(|hooks| hooks.iter())
            .filter(|hook| {
                hook["statusMessage"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("ai-memory"))
            })
            .count()
    };
    assert!(
        count_ours(&config) > 0,
        "install must write ai-memory capture hooks"
    );

    let uninstall = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .output()
        .unwrap();
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );

    // Every ai-memory capture hook is gone.
    assert_eq!(
        count_ours(&config),
        0,
        "uninstall --only hooks must withdraw every ai-memory ZCode hook"
    );
    // The user's own hook, model and hook-level settings survive.
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(after["model"], "fixture-model", "model must survive");
    assert_eq!(
        after["hooks"]["enabled"], true,
        "hook-level settings must survive"
    );
    assert_eq!(after["hooks"]["maxOutputBytes"], 65536);
    let session_start = after["hooks"]["events"]["SessionStart"]
        .as_array()
        .expect("SessionStart must survive for the unrelated hook");
    let unrelated_survives = session_start
        .iter()
        .filter_map(|group| group["hooks"].as_array())
        .flat_map(|hooks| hooks.iter())
        .any(|hook| hook["statusMessage"].as_str() == Some("unrelated hook"));
    assert!(
        unrelated_survives,
        "the third-party hook must survive: {after}"
    );
    assert_eq!(
        after["hooks"]["events"]["PermissionRequest"],
        serde_json::json!([]),
        "events ai-memory never wrote must survive: {after}"
    );
}

/// Factory Droid (#1240): `install-mcp` and `install-hooks` merge into
/// `~/.factory/mcp.json` and the bare `~/.factory/hooks.json` event map
/// around the user's own entries, and `uninstall` removes only ai-memory's.
#[test]
fn droid_install_and_uninstall_round_trip_preserves_user_entries() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let mcp = home.path().join(".factory/mcp.json");
    let hooks = home.path().join(".factory/hooks.json");
    write_file(
        &mcp,
        r#"{"mcpServers":{"other":{"type":"http","url":"https://other.example/mcp"}}}"#,
    );
    write_file(
        &hooks,
        r#"{"PreToolUse":[{"matcher":"Execute","hooks":[{"type":"command","command":"/usr/local/bin/guard.sh"}]}]}"#,
    );

    for args in [
        &["install-mcp", "--client", "droid", "--apply"][..],
        &["install-hooks", "--agent", "droid", "--apply"][..],
    ] {
        let out = command_with_home(home.path()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let installed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert_eq!(installed["mcpServers"]["ai-memory"]["type"], "http");
    assert_eq!(
        installed["mcpServers"]["other"]["url"],
        "https://other.example/mcp"
    );
    let wired: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&hooks).unwrap()).unwrap();
    let pre = wired["PreToolUse"].as_array().unwrap();
    assert_eq!(pre.len(), 2, "{wired}");
    assert!(
        pre[1]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("--agent droid"),
        "{wired}"
    );
    assert!(wired["SessionEnd"].is_array(), "{wired}");

    let uninstall = command_with_home(home.path())
        .args(["uninstall", "--apply", "--yes"])
        .output()
        .unwrap();
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    let removed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert!(removed["mcpServers"].get("ai-memory").is_none());
    assert_eq!(
        removed["mcpServers"]["other"]["url"],
        "https://other.example/mcp"
    );
    let unwired = std::fs::read_to_string(&hooks).unwrap();
    assert!(!unwired.contains("--agent droid"), "{unwired}");
    let unwired: serde_json::Value = serde_json::from_str(&unwired).unwrap();
    assert_eq!(
        unwired["PreToolUse"][0]["hooks"][0]["command"],
        "/usr/local/bin/guard.sh"
    );
}

#[test]
fn swival_mcp_install_and_uninstall_round_trip_from_nested_directory() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let nested = project.path().join("src").join("nested");
    std::fs::create_dir_all(project.path().join(".git")).unwrap();
    std::fs::create_dir_all(&nested).unwrap();
    let mcp = project.path().join(".swival/mcp.json");
    write_file(&mcp, r#"{"mcpServers":{"other":{"command":"other-mcp"}}}"#);

    let install = command_with_home(home.path())
        .args(["install-mcp", "--client", "swival", "--apply"])
        .current_dir(&nested)
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let installed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert_eq!(installed["mcpServers"]["ai-memory"]["type"], "http");
    assert_eq!(
        installed["mcpServers"]["other"]["command"], "other-mcp",
        "install must preserve sibling servers"
    );

    let uninstall = run_uninstall(
        &nested,
        home.path(),
        &["uninstall", "--apply", "--only", "mcp", "--yes"],
    );
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    let removed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert!(removed["mcpServers"].get("ai-memory").is_none());
    assert_eq!(removed["mcpServers"]["other"]["command"], "other-mcp");
}

#[test]
fn uninstall_mcp_name_narrows_endpoint_match() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let claude = home.path().join(".claude.json");
    std::fs::write(
        &claude,
        r#"{
          "mcpServers": {
            "ai-memory": {"url":"http://127.0.0.1:49374/mcp"},
            "ai-memory-alt": {"url":"http://127.0.0.1:49374/mcp"}
          }
        }"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args([
            "uninstall",
            "--apply",
            "--only",
            "mcp",
            "--mcp-name",
            "ai-memory",
            "--yes",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&claude).unwrap()).unwrap();
    assert!(after["mcpServers"].get("ai-memory").is_none());
    assert!(after["mcpServers"].get("ai-memory-alt").is_some());
}

#[test]
fn uninstall_dry_run_changes_nothing() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let claude = home.path().join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    let original = r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"AI_MEMORY_HOOK_URL=x /a/stop.sh"}]}]}}"#;
    std::fs::write(claude.join("settings.json"), original).unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--only", "hooks"]) // no --apply
        .status()
        .unwrap();
    assert!(status.success());

    let after = std::fs::read_to_string(claude.join("settings.json")).unwrap();
    assert_eq!(after, original, "dry-run must not modify the file");
}

#[test]
fn default_uninstall_removes_managed_skills_across_roots_and_preserves_user_content() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let managed_content = managed_skill_content();

    let project_claude = project.path().join(".claude/skills");
    let project_agents = project.path().join(".agents/skills");
    let project_devin = project.path().join(".devin/skills");
    let global_claude = home.path().join(".claude/skills");
    let global_agents = home.path().join(".agents/skills");
    let global_devin = home.path().join(".devin/skills");

    let managed_paths = [
        project_claude.join(MANAGED_SKILLS[0].relative_path),
        project_agents.join(MANAGED_SKILLS[2].relative_path),
        project_devin.join(MANAGED_SKILLS[1].relative_path),
        global_claude.join(MANAGED_SKILLS[3].relative_path),
        global_agents.join(MANAGED_SKILLS[4].relative_path),
        global_devin.join(MANAGED_SKILLS[0].relative_path),
    ];
    for path in &managed_paths {
        write_file(path, &managed_content);
    }

    let unmanaged_same_name = project_claude.join(MANAGED_SKILLS[1].relative_path);
    let unmanaged_content = "---\nname: ai-memory-handoff\n---\nuser-owned same-name skill\n";
    write_file(&unmanaged_same_name, unmanaged_content);

    let unrelated_sibling = project_claude.join("user-skill/SKILL.md");
    write_file(&unrelated_sibling, "---\nname: user-skill\n---\nkeep me\n");

    let extra_file_in_managed_dir = managed_paths[1].parent().unwrap().join("notes.txt");
    write_file(&extra_file_in_managed_dir, "keep this sibling file\n");

    let output = run_uninstall(
        project.path(),
        home.path(),
        &["uninstall", "--apply", "--yes"],
    );
    assert!(
        output.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    for path in &managed_paths {
        assert!(
            !path.exists(),
            "managed skill file should be removed: {path:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&unmanaged_same_name).unwrap(),
        unmanaged_content,
        "unmanaged same-name skill must be preserved"
    );
    assert!(
        unrelated_sibling.exists(),
        "unrelated sibling skill survives"
    );
    assert!(
        extra_file_in_managed_dir.exists(),
        "non-empty managed skill directory must not be removed"
    );
    assert!(
        !managed_paths[0].parent().unwrap().exists(),
        "empty managed skill directory should be removed"
    );
    assert!(
        !project_devin.exists(),
        "empty Devin skills root should be removed"
    );
    assert!(
        !global_claude.exists() && !global_agents.exists() && !global_devin.exists(),
        "empty global skill roots should be removed"
    );
}

#[test]
fn install_skills_then_uninstall_only_skills_round_trips() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();

    let install = command_with_home(home.path())
        .args(["install-skills", "--scope", "project", "--agent", "both"])
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "install-skills failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );

    for root in [
        project.path().join(".claude/skills"),
        project.path().join(".agents/skills"),
    ] {
        for skill in MANAGED_SKILLS {
            assert!(root.join(skill.relative_path).exists());
        }
    }

    let uninstall = run_uninstall(
        project.path(),
        home.path(),
        &["uninstall", "--only", "skills", "--apply", "--yes"],
    );
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );

    assert!(
        !project.path().join(".claude/skills").exists(),
        "empty Claude skills root should be removed"
    );
    assert!(
        !project.path().join(".agents/skills").exists(),
        "empty .agents skills root should be removed"
    );
}

/// `install-skills --scope global --agent antigravity` writes the managed
/// skills into both roots Antigravity reads, `~/.gemini/config/skills` (App
/// and IDE) and `~/.gemini/antigravity-cli/skills` (CLI), and not into
/// `~/.agents/skills`. A re-run changes nothing, and `uninstall --only skills`
/// takes the skills back out of both roots while the user's own skill and
/// Antigravity's MCP config beside them stay.
#[test]
fn antigravity_global_skills_install_idempotently_and_uninstall_from_both_roots() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let roots = [
        home.path().join(".gemini/config/skills"),
        home.path().join(".gemini/antigravity-cli/skills"),
    ];
    let user_skill = roots[0].join("user-skill/SKILL.md");
    write_file(&user_skill, "---\nname: user-skill\n---\nkeep me\n");
    let mcp_config = home.path().join(".gemini/config/mcp_config.json");
    write_file(&mcp_config, "{}\n");

    let install = || {
        command_with_home(home.path())
            .args([
                "install-skills",
                "--scope",
                "global",
                "--agent",
                "antigravity",
            ])
            .current_dir(project.path())
            .output()
            .unwrap()
    };
    let first = install();
    assert!(
        first.status.success(),
        "install-skills failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    for root in &roots {
        for skill in MANAGED_SKILLS {
            assert!(
                root.join(skill.relative_path).is_file(),
                "{}",
                root.join(skill.relative_path).display()
            );
        }
    }
    assert!(!home.path().join(".agents/skills").exists());

    let second = install();
    assert!(
        second.status.success(),
        "re-run failed: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert_eq!(
        stdout.matches("already up to date").count(),
        roots.len() * MANAGED_SKILLS.len(),
        "{stdout}"
    );

    let uninstall = run_uninstall(
        project.path(),
        home.path(),
        &["uninstall", "--only", "skills", "--apply", "--yes"],
    );
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    for root in &roots {
        for skill in MANAGED_SKILLS {
            assert!(!root.join(skill.relative_path).exists());
        }
    }
    assert!(user_skill.exists(), "the user's own skill must survive");
    assert!(mcp_config.exists(), "Antigravity's MCP config must survive");
}

#[test]
fn uninstall_only_skills_leaves_custom_target_dir_for_manual_cleanup() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let custom_root = project.path().join("custom-skills");

    let install = command_with_home(home.path())
        .args([
            "install-skills",
            "--target-dir",
            custom_root.to_str().unwrap(),
        ])
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "install-skills failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );

    let custom_skill = custom_root.join(MANAGED_SKILLS[0].relative_path);
    assert!(custom_skill.exists());

    let uninstall = run_uninstall(
        project.path(),
        home.path(),
        &["uninstall", "--only", "skills", "--apply", "--yes"],
    );
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );

    assert!(
        custom_skill.exists(),
        "custom --target-dir skill roots are intentionally left for manual cleanup"
    );
    assert!(!project.path().join(".claude/skills").exists());
    assert!(!project.path().join(".agents/skills").exists());
}

#[test]
fn uninstall_skills_dry_run_reports_plan_without_mutating() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let skill_path = project
        .path()
        .join(".claude/skills")
        .join(MANAGED_SKILLS[0].relative_path);
    let original = managed_skill_content();
    write_file(&skill_path, &original);

    let output = run_uninstall(
        project.path(),
        home.path(),
        &["uninstall", "--only", "skills"],
    );
    assert!(
        output.status.success(),
        "dry-run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("would delete"), "stdout was: {stdout}");
    assert!(
        stdout.contains("managed Agent Skill"),
        "stdout was: {stdout}"
    );
    assert!(
        normalize_path_text(&stdout)
            .contains(&normalize_path_text(skill_path.display().to_string())),
        "stdout was: {stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(&skill_path).unwrap(),
        original,
        "dry-run must not remove or rewrite managed skill"
    );
}

#[test]
fn uninstall_purge_data_apply_wipes() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for sub in ["wiki", "db", "raw"] {
        std::fs::create_dir_all(data.path().join(sub)).unwrap();
        std::fs::write(data.path().join(sub).join("f.txt"), b"x").unwrap();
    }
    std::fs::create_dir_all(data.path().join("logs")).unwrap();
    std::fs::write(data.path().join("logs/app.log"), b"l").unwrap();

    let out = command_with_home(home.path())
        .args(["uninstall", "--apply", "--yes", "--purge-data"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        // Exercises the WIPE, not the live-process guard; opt out so an
        // unrelated `ai-memory` on the machine can't make it flake. The
        // dedicated guard test below does NOT set this.
        .env("AI_MEMORY_TEST_NO_PROCESS_GUARD", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    for sub in ["wiki", "db", "raw"] {
        assert!(data.path().join(sub).is_dir(), "{sub} dir should remain");
        assert!(
            !data.path().join(sub).join("f.txt").exists(),
            "{sub} emptied"
        );
    }
    assert!(data.path().join("logs/app.log").exists(), "logs preserved");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("✓ purged"), "stdout was: {stdout}");
}

#[test]
fn uninstall_dry_run_previews_purge() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for sub in ["wiki", "db", "raw"] {
        std::fs::create_dir_all(data.path().join(sub)).unwrap();
        std::fs::write(data.path().join(sub).join("f.txt"), b"x").unwrap();
    }

    let out = command_with_home(home.path())
        .args(["uninstall", "--purge-data"]) // dry-run: no --apply
        .env("AI_MEMORY_DATA_DIR", data.path())
        // Dry-run still hits the purge guard before previewing; opt out so an
        // unrelated live `ai-memory` can't flake the preview.
        .env("AI_MEMORY_TEST_NO_PROCESS_GUARD", "1")
        .output()
        .unwrap();
    assert!(out.status.success());

    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("would purge"), "stdout was: {stdout}");
    let normalized_stdout = normalize_path_text(&stdout);
    for sub in ["wiki", "db", "raw"] {
        let p = data.path().join(sub);
        let expected_path = p.canonicalize().unwrap_or_else(|_| p.clone());
        let expected = normalize_path_text(expected_path.display().to_string());
        assert!(
            normalized_stdout.contains(&format!("would purge {expected}")),
            "missing full {sub} path {expected} in: {stdout}"
        );
        // Dry-run must not delete.
        assert!(p.join("f.txt").exists(), "{sub} must be untouched");
    }
}

/// Best-effort, NOT in the default run (sysinfo reads the real process
/// table). Spawns a REAL sibling `ai-memory` process — as opposed to the
/// `AI_MEMORY_TEST_FORCE_SIBLING_PIDS` injection seam the tests below use —
/// so the actual sysinfo scan itself stays covered, not just the refusal
/// logic downstream of it. Asserts `--purge-data` refuses up front, leaving
/// the wiring intact. Run with:
/// `cargo test -p ai-memory-cli --test removal -- --ignored`.
#[test]
#[ignore]
fn purge_data_refuses_when_sibling_alive() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let claude = home.path().join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    let settings = claude.join("settings.json");
    let original = r#"{"hooks":{"Stop":[{"matcher":"","hooks":[{"type":"command","command":"AI_MEMORY_HOOK_URL=x /a/stop.sh"}]}]}}"#;
    std::fs::write(&settings, original).unwrap();

    // Long-lived sibling `ai-memory` process.
    let mut serve = command_with_home(home.path())
        .arg("serve")
        .env("AI_MEMORY_DATA_DIR", data.path())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(800));

    let out = command_with_home(home.path())
        .args(["uninstall", "--apply", "--yes", "--purge-data"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        .output()
        .unwrap();

    serve.kill().ok();
    serve.wait().ok();

    assert!(
        !out.status.success(),
        "should refuse while a sibling is alive"
    );
    // All-or-nothing: wiring must be untouched.
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        original,
        "no wiring should be removed when the purge is refused up front"
    );
}

// ----------------------------------------------------------------
// Process-guard injection seam (`AI_MEMORY_TEST_FORCE_SIBLING_PIDS`).
//
// `process_guard::sibling_processes()` normally either does a real sysinfo
// scan, or (only under `cfg!(test)` / `AI_MEMORY_TEST_NO_PROCESS_GUARD`)
// short-circuits to "no siblings" — which made the guard's REFUSAL branch
// untestable from an in-process test and left `purge_data_refuses_when_
// sibling_alive` above `#[ignore]`d, needing a real spawned sibling. These
// tests exercise the refusal deterministically via the injection seam,
// against every direct-disk lifecycle command the guard protects: `reset`,
// `restore`, `reindex`, and `uninstall --purge-data`.
// ----------------------------------------------------------------

/// `reset --confirm` refuses while a sibling is reported alive, and leaves
/// the data dir completely untouched.
#[test]
fn reset_refuses_when_sibling_pid_is_injected() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for sub in ["wiki", "db", "raw"] {
        std::fs::create_dir_all(data.path().join(sub)).unwrap();
        std::fs::write(data.path().join(sub).join("f.txt"), b"x").unwrap();
    }

    let out = command_with_home(home.path())
        .args(["reset", "--confirm"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        .env("AI_MEMORY_TEST_FORCE_SIBLING_PIDS", "424242")
        .output()
        .unwrap();

    assert!(
        !out.status.success(),
        "should refuse while a sibling is alive"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("refusing to reset") && stderr.contains("424242"),
        "stderr was: {stderr}"
    );
    for sub in ["wiki", "db", "raw"] {
        assert!(
            data.path().join(sub).join("f.txt").exists(),
            "{sub}/f.txt must survive a refused reset"
        );
    }
}

/// The control: an explicitly EMPTY injected sibling list must not block a
/// legitimate `reset --confirm`.
#[test]
fn reset_proceeds_when_injected_sibling_list_is_empty() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for sub in ["wiki", "db", "raw"] {
        std::fs::create_dir_all(data.path().join(sub)).unwrap();
        std::fs::write(data.path().join(sub).join("f.txt"), b"x").unwrap();
    }

    let out = command_with_home(home.path())
        .args(["reset", "--confirm"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        .env("AI_MEMORY_TEST_FORCE_SIBLING_PIDS", "")
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    for sub in ["wiki", "db", "raw"] {
        assert!(
            !data.path().join(sub).join("f.txt").exists(),
            "{sub} must be wiped once the guard reports no siblings"
        );
    }
}

/// `restore --from` refuses while a sibling is reported alive, before ever
/// checking whether the source tarball exists.
#[test]
fn restore_refuses_when_sibling_pid_is_injected() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    let out = command_with_home(home.path())
        .args(["restore", "--from", "/does/not/exist.tar.gz"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        .env("AI_MEMORY_TEST_FORCE_SIBLING_PIDS", "424242")
        .output()
        .unwrap();

    assert!(
        !out.status.success(),
        "should refuse while a sibling is alive"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("refusing to restore") && stderr.contains("424242"),
        "stderr was: {stderr}"
    );
    assert!(
        !stderr.contains("not found"),
        "the guard must refuse BEFORE the missing-tarball check runs: {stderr}"
    );
}

/// The control: an explicitly EMPTY injected sibling list lets `restore` past
/// the guard — it then fails on the next check (missing tarball) instead of
/// the busy message, proving the guard itself is not what stopped it.
#[test]
fn restore_proceeds_when_injected_sibling_list_is_empty() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    let out = command_with_home(home.path())
        .args(["restore", "--from", "/does/not/exist.tar.gz"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        .env("AI_MEMORY_TEST_FORCE_SIBLING_PIDS", "")
        .output()
        .unwrap();

    assert!(!out.status.success(), "still fails, but past the guard");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("not found"),
        "expected the missing-tarball error once no sibling is reported: {stderr}"
    );
    assert!(
        !stderr.contains("refusing to restore"),
        "stderr was: {stderr}"
    );
}

/// `reindex` refuses while a sibling is reported alive, before ever opening
/// the SQLite store.
#[test]
fn reindex_refuses_when_sibling_pid_is_injected() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("wiki")).unwrap();

    let out = command_with_home(home.path())
        .args(["reindex"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        .env("AI_MEMORY_TEST_FORCE_SIBLING_PIDS", "424242")
        .output()
        .unwrap();

    assert!(
        !out.status.success(),
        "should refuse while a sibling is alive"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("refusing to reindex") && stderr.contains("424242"),
        "stderr was: {stderr}"
    );
    // Nothing should have been created; the guard runs before `Store::open`.
    assert!(
        !data.path().join("db").join("memory.sqlite").exists(),
        "the guard must refuse before the store is opened/created"
    );
}

/// The control: an explicitly EMPTY injected sibling list lets `reindex`
/// proceed and actually rebuild the (empty) index.
#[test]
fn reindex_proceeds_when_injected_sibling_list_is_empty() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("wiki")).unwrap();

    let out = command_with_home(home.path())
        .args(["reindex"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        .env("AI_MEMORY_TEST_FORCE_SIBLING_PIDS", "")
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        data.path().join("db").join("memory.sqlite").exists(),
        "reindex must have opened/created the store once no sibling is reported"
    );
}

/// `uninstall --purge-data` refuses while a sibling is reported alive, and
/// leaves the data dir untouched — the sibling of the ignored real-process
/// test above, but deterministic and in the default run.
#[test]
fn uninstall_purge_data_refuses_when_sibling_pid_is_injected() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for sub in ["wiki", "db", "raw"] {
        std::fs::create_dir_all(data.path().join(sub)).unwrap();
        std::fs::write(data.path().join(sub).join("f.txt"), b"x").unwrap();
    }

    let out = command_with_home(home.path())
        .args(["uninstall", "--apply", "--yes", "--purge-data"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        .env("AI_MEMORY_TEST_FORCE_SIBLING_PIDS", "424242")
        .output()
        .unwrap();

    assert!(
        !out.status.success(),
        "should refuse while a sibling is alive"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("refusing to purge data") && stderr.contains("424242"),
        "stderr was: {stderr}"
    );
    for sub in ["wiki", "db", "raw"] {
        assert!(
            data.path().join(sub).join("f.txt").exists(),
            "{sub}/f.txt must survive a refused purge"
        );
    }
}

/// The control: an explicitly EMPTY injected sibling list must not block a
/// legitimate `uninstall --apply --yes --purge-data`.
#[test]
fn uninstall_purge_data_proceeds_when_injected_sibling_list_is_empty() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    for sub in ["wiki", "db", "raw"] {
        std::fs::create_dir_all(data.path().join(sub)).unwrap();
        std::fs::write(data.path().join(sub).join("f.txt"), b"x").unwrap();
    }

    let out = command_with_home(home.path())
        .args(["uninstall", "--apply", "--yes", "--purge-data"])
        .env("AI_MEMORY_DATA_DIR", data.path())
        .env("AI_MEMORY_TEST_FORCE_SIBLING_PIDS", "")
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    for sub in ["wiki", "db", "raw"] {
        assert!(
            !data.path().join(sub).join("f.txt").exists(),
            "{sub} must be purged once the guard reports no siblings"
        );
    }
}

#[test]
fn uninstall_devin_hooks_preserves_user_entries() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let devin = home.path().join(".devin");
    std::fs::create_dir_all(&devin).unwrap();
    let hooks = devin.join("hooks.v1.json");
    std::fs::write(
        &hooks,
        r#"{
          "SessionStart": [
            {"type":"command","command":"AI_MEMORY_HOOK_URL=http://h /x/session-start.sh"},
            {"type":"command","command":"/usr/bin/user-session-start"}
          ],
          "SessionEnd": [
            {"type":"command","command":"AI_MEMORY_HOOK_URL=http://h /x/session-end.sh"}
          ]
        }"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&hooks).unwrap()).unwrap();
    assert_eq!(
        after["SessionStart"].as_array().unwrap().len(),
        1,
        "third-party entry in same event must survive"
    );
    assert!(after.get("SessionEnd").is_none());
    assert!(
        after.get("hooks").is_none(),
        "hooks.v1.json must remain flat"
    );
}

#[test]
fn uninstall_devin_removes_from_both_targets() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let devin = home.path().join(".devin");
    std::fs::create_dir_all(&devin).unwrap();

    // Both hooks.v1.json and config.json with ai-memory entries
    let hooks_v1 = devin.join("hooks.v1.json");
    std::fs::write(
        &hooks_v1,
        r#"{"SessionStart":[{"type":"command","command":"AI_MEMORY_HOOK_URL=http://h /x/session-start.sh"}]}"#,
    )
    .unwrap();

    let config = devin.join("config.json");
    std::fs::write(
        &config,
        r#"{"hooks":{"SessionStart":[{"type":"command","command":"AI_MEMORY_HOOK_URL=http://h /x/session-start.sh"}]}}"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after_hooks: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&hooks_v1).unwrap()).unwrap();
    assert!(after_hooks.get("SessionStart").is_none());
    assert!(
        after_hooks.get("hooks").is_none(),
        "hooks.v1.json must remain flat"
    );

    let after_config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert!(after_config["hooks"].get("SessionStart").is_none());
}

#[test]
fn uninstall_mcp_removes_devin_only() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let devin = home.path().join(".devin");
    std::fs::create_dir_all(&devin).unwrap();
    let config = devin.join("config.json");
    std::fs::write(
        &config,
        r#"{
          "mcpServers": {
            "ai-memory": {"url":"http://127.0.0.1:49374/mcp"},
            "other-mcp": {"url":"http://other/mcp"}
          }
        }"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args([
            "uninstall",
            "--apply",
            "--only",
            "mcp",
            "--mcp-url",
            "http://127.0.0.1:49374/mcp",
            "--yes",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert!(after["mcpServers"].get("ai-memory").is_none());
    assert!(
        after["mcpServers"].get("other-mcp").is_some(),
        "third-party MCP server must survive"
    );
}

#[test]
fn uninstall_kimi_code_hooks_preserves_user_entries() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let kimi = home.path().join(".kimi-code");
    std::fs::create_dir_all(&kimi).unwrap();
    let config = kimi.join("config.toml");
    std::fs::write(
        &config,
        r#"model = "kimi-k2"

[providers.kimi]
base_url = "https://api.moonshot.cn/v1"
api_key = "sk-user-key"

[[hooks]]
event = "SessionStart"
command = "AI_MEMORY_HOOK_URL=http://h /x/session-start.sh"

[[hooks]]
event = "SessionStart"
matcher = "*"
command = "/usr/bin/user-session-start"
timeout = 10

[[hooks]]
event = "Stop"
command = "'/usr/local/bin/ai-memory' hook --event stop --agent kimi-code --server-url http://h:49374"
"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after = std::fs::read_to_string(&config).unwrap();
    let doc: toml_edit::DocumentMut = after.parse().unwrap();
    assert_eq!(doc.get("model").and_then(|m| m.as_str()), Some("kimi-k2"));
    assert_eq!(
        doc.get("providers")
            .and_then(|p| p.get("kimi"))
            .and_then(|k| k.get("api_key"))
            .and_then(|k| k.as_str()),
        Some("sk-user-key"),
        "[providers] table must survive"
    );
    let hooks = doc
        .get("hooks")
        .and_then(toml_edit::Item::as_array_of_tables)
        .expect("third-party [[hooks]] entries must survive");
    assert_eq!(hooks.len(), 1, "only ai-memory rules removed");
    assert_eq!(
        hooks
            .get(0)
            .and_then(|t| t.get("command"))
            .and_then(|c| c.as_str()),
        Some("/usr/bin/user-session-start")
    );
    assert!(
        !after.contains("AI_MEMORY_HOOK_URL") && !after.contains("--agent kimi-code"),
        "no ai-memory hook command may remain: {after}"
    );
}

#[test]
fn uninstall_kiro_cli_hooks_removes_v2_and_v3_entries_but_preserves_user_hooks() {
    let _guard = cli_test_lock();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let kiro = home.path().join(".kiro");

    // v2 engine surface: an agent config with a third-party hook next to ours.
    let agents = kiro.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    let agent_config = agents.join("dev.json");
    std::fs::write(
        &agent_config,
        r#"{
  "name": "dev",
  "tools": ["*"],
  "hooks": {
    "agentSpawn": [
      {"command": "git status"},
      {"command": "echo ai-memory status"},
      {"command": "AI_MEMORY_HOOK_URL=http://h /x/hooks/kiro-cli/session-start.sh", "max_output_size": 65536}
    ],
    "stop": [
      {"command": "'/usr/local/bin/ai-memory' hook --event stop --agent kiro-cli --server-url http://h:49374"}
    ]
  }
}"#,
    )
    .unwrap();

    let local_agent = project.path().join(".kiro/agents/local.json");
    write_file(
        &local_agent,
        r#"{"name":"local","hooks":{"stop":[{"command":"/x/hooks/kiro-cli/stop.sh"}]}}"#,
    );

    // v3 standalone surface: one ai-memory hook next to a third-party hook.
    let hooks_dir = kiro.join("hooks");
    std::fs::create_dir_all(&hooks_dir).unwrap();
    let v3_file = hooks_dir.join("ai-memory.json");
    std::fs::write(
        &v3_file,
        r#"{
  "version": "v1",
  "hooks": [
    {"name": "ai-memory-session-start", "trigger": "SessionStart",
     "action": {"type": "command", "command": "/x/hooks/kiro-cli/session-start.sh"}, "timeout": 10},
    {"name": "lint-on-save", "trigger": "PostFileSave", "matcher": "\\.rs$",
     "action": {"type": "command", "command": "cargo fmt"}}
  ]
}"#,
    )
    .unwrap();
    // A neighbouring third-party hooks file must never be touched.
    let third_party_file = hooks_dir.join("team-hooks.json");
    let third_party_body = r#"{"version":"v1","hooks":[{"name":"security-check","trigger":"PreToolUse","action":{"type":"command","command":"/usr/bin/audit"}}]}"#;
    std::fs::write(&third_party_file, third_party_body).unwrap();

    let status = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "hooks", "--yes"])
        .current_dir(project.path())
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let agent_after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&agent_config).unwrap()).unwrap();
    assert_eq!(agent_after["name"], "dev", "agent definition must survive");
    let spawn = agent_after["hooks"]["agentSpawn"].as_array().unwrap();
    assert_eq!(spawn.len(), 2, "only exact ai-memory entries removed");
    assert_eq!(spawn[0]["command"], "git status");
    assert_eq!(spawn[1]["command"], "echo ai-memory status");
    assert!(
        agent_after["hooks"].get("stop").is_none(),
        "an event array left empty is dropped"
    );
    let local_after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&local_agent).unwrap()).unwrap();
    assert!(
        local_after.get("hooks").is_none(),
        "project-local ai-memory hooks must also be removed"
    );

    let v3_after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&v3_file).unwrap()).unwrap();
    let v3_hooks = v3_after["hooks"].as_array().unwrap();
    assert_eq!(
        v3_hooks.len(),
        1,
        "only the exact ai-memory v3 hook is removed"
    );
    assert_eq!(v3_hooks[0]["name"], "lint-on-save");

    assert_eq!(
        std::fs::read_to_string(&third_party_file).unwrap(),
        third_party_body,
        "third-party hooks files must stay byte-identical"
    );
}

#[test]
fn uninstall_mcp_custom_url_removes_kimi_code_only_by_endpoint() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    // KIMI_CODE_HOME moves the whole data dir; point it away from HOME to
    // prove uninstall honours the override.
    let kimi = home.path().join("custom-kimi-home");
    std::fs::create_dir_all(&kimi).unwrap();
    let mcp = kimi.join("mcp.json");
    std::fs::write(
        &mcp,
        r#"{
          "mcpServers": {
            "ai-memory": {"url":"http://example.invalid/mcp"},
            "custom-memory": {"url":"http://lan:49374/mcp"},
            "other": {"url":"http://other/mcp","headers":{"Authorization":"Bearer t"}}
          }
        }"#,
    )
    .unwrap();

    let status = command_with_home(home.path())
        .args([
            "uninstall",
            "--apply",
            "--only",
            "mcp",
            "--mcp-url",
            "http://lan:49374/mcp",
            "--yes",
        ])
        .env("KIMI_CODE_HOME", &kimi)
        .status()
        .unwrap();
    assert!(status.success(), "uninstall failed");

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert!(after["mcpServers"].get("custom-memory").is_none());
    assert!(
        after["mcpServers"].get("ai-memory").is_some(),
        "same name with a different endpoint must survive"
    );
    assert!(after["mcpServers"].get("other").is_some());
}

#[test]
fn default_uninstall_removes_installed_kimi_code_flavored_url() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let kimi = home.path().join(".kimi-code");
    std::fs::create_dir_all(&kimi).unwrap();
    let mcp = kimi.join("mcp.json");
    std::fs::write(
        &mcp,
        r#"{"mcpServers":{"other":{"url":"http://other/mcp"}}}"#,
    )
    .unwrap();

    let install = command_with_home(home.path())
        .args([
            "install-mcp",
            "--client",
            "kimi-code",
            "--server-url",
            "http://127.0.0.1:49374",
            "--apply",
        ])
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "install-mcp failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let installed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert_eq!(
        installed["mcpServers"]["ai-memory"]["url"],
        "http://127.0.0.1:49374/mcp?flavor=moonshot"
    );

    let output = command_with_home(home.path())
        .args(["uninstall", "--apply", "--only", "mcp", "--yes"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
    assert!(
        after["mcpServers"].get("ai-memory").is_none(),
        "the exact flavored URL install-mcp writes must be removed"
    );
    assert!(after["mcpServers"].get("other").is_some());
}

/// `ai-memory run` skips auto-wire while its sentinel exists, so an uninstall
/// that leaves one makes the next managed launch skip wiring and capture
/// nothing. Hooks or MCP in scope clear every sentinel, even with no other
/// wiring left; instructions and skills leave them alone.
#[test]
fn uninstall_clears_autowire_sentinels_with_hooks_or_mcp() {
    let _guard = cli_test_lock();
    for only in [
        None,
        Some("hooks"),
        Some("mcp"),
        Some("instructions"),
        Some("skills"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let state = home.path().join(".ai-memory-data/autowire-state");
        std::fs::create_dir_all(&state).unwrap();
        let sentinels = [
            state.join(format!(
                "claude-code-{}-0123456789abcdef",
                env!("CARGO_PKG_VERSION")
            )),
            // An older release's name, before the location hash.
            state.join("codex-2.3.1"),
        ];
        for path in &sentinels {
            std::fs::write(path, b"").unwrap();
        }
        let foreign = state.join("notes.txt");
        std::fs::write(&foreign, "not a sentinel").unwrap();
        let clears = matches!(only, None | Some("hooks" | "mcp"));
        let uninstall = |extra: &[&str]| {
            let mut args = vec!["uninstall"];
            if let Some(only) = only {
                args.extend(["--only", only]);
            }
            args.extend_from_slice(extra);
            let output = command_with_home(home.path())
                .args(&args)
                .current_dir(project.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let plan = uninstall(&[]);
        assert_eq!(
            plan.contains("auto-wire sentinel"),
            clears,
            "{only:?}: {plan}"
        );
        assert!(
            sentinels.iter().all(|path| path.exists()),
            "a dry run must not delete"
        );
        uninstall(&["--apply", "--yes"]);
        for path in &sentinels {
            assert_eq!(path.exists(), !clears, "{only:?}: {}", path.display());
        }
        assert!(
            foreign.exists(),
            "a file auto-wire did not write must survive"
        );
    }
}

/// The stored hook bearer is read by the hooks, so only an uninstall that
/// removes them may delete it.
#[test]
fn uninstall_keeps_the_hook_bearer_unless_hooks_are_removed() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = command_with_home(home.path())
            .args(args)
            .current_dir(project.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&["install-mcp", "--client", "claude-code", "--apply"]);
    run(&["install-hooks", "--agent", "claude-code", "--apply"]);
    let data = home.path().join(".ai-memory-data");
    let bearer = [data.join("auth-token"), data.join("auth-header")];
    for path in &bearer {
        std::fs::write(path, "secret\n").unwrap();
    }

    run(&["uninstall", "--only", "mcp", "--apply", "--yes"]);
    for path in &bearer {
        assert!(path.exists(), "--only mcp removed {}", path.display());
    }
    run(&["uninstall", "--only", "hooks", "--apply", "--yes"]);
    for path in &bearer {
        assert!(
            !path.exists(),
            "removing the hooks keeps {}",
            path.display()
        );
    }
}

fn assert_uninstall_preserves_configured_root_token(
    only: Option<&str>,
    root_name: &str,
    absolute: bool,
) {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let data = home.path().join(".ai-memory-data");
    std::fs::create_dir_all(&data).unwrap();
    let data = data.canonicalize().unwrap();
    let relative = Path::new("auth-tokens").join(root_name);
    let root = data.join(&relative);
    let setting = if absolute { root.clone() } else { relative };
    let config = format!(
        "[auth]\nbearer_token_file = {}\n",
        serde_json::to_string(&setting.to_string_lossy()).unwrap()
    );
    write_file(&data.join("config.toml"), &config);
    write_file(&root, "persistent-root-token\n");
    let installed = command_with_home(home.path())
        .args(["install-hooks", "--agent", "claude-code", "--apply"])
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(
        installed.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let profile = data.join("auth-tokens/remote");
    write_file(&profile, "profile-token\n");
    write_file(&data.join("auth-token"), "stored-hook-token\n");
    write_file(
        &data.join("auth-header"),
        "Authorization: Bearer stored-hook-token\n",
    );
    let mut command = command_with_home(home.path());
    command
        .env("AI_MEMORY_AUTH_TOKEN", "temporary-uninstall-token")
        .args(["uninstall", "--apply", "--yes"])
        .current_dir(project.path());
    if let Some(only) = only {
        command.args(["--only", only]);
    }
    let removed = command.output().unwrap();
    assert!(
        removed.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&root).ok().as_deref(),
        Some("persistent-root-token\n"),
        "an environment override must not delete the server's configured token"
    );
    assert_eq!(
        std::fs::read_to_string(data.join("config.toml")).unwrap(),
        config
    );
    assert!(
        !profile.exists(),
        "a profile credential must still be removed"
    );
    for file in ["auth-token", "auth-header"] {
        assert!(
            !data.join(file).exists(),
            "the hooks' {file} must be removed"
        );
    }
}

#[test]
fn full_uninstall_keeps_relative_root_token_with_environment_override() {
    assert_uninstall_preserves_configured_root_token(None, "default", false);
}

#[test]
fn hooks_uninstall_keeps_relative_root_token_with_environment_override() {
    assert_uninstall_preserves_configured_root_token(Some("hooks"), "default", false);
}

#[test]
fn uninstall_keeps_custom_relative_root_token_with_environment_override() {
    assert_uninstall_preserves_configured_root_token(None, "custom-root", false);
}

#[test]
fn full_uninstall_keeps_absolute_root_token_with_environment_override() {
    assert_uninstall_preserves_configured_root_token(None, "custom-root", true);
}

#[test]
fn hooks_uninstall_keeps_absolute_root_token_with_environment_override() {
    assert_uninstall_preserves_configured_root_token(Some("hooks"), "custom-root", true);
}

/// `install-mcp --apply --auth-token` for Claude Code stores the key where the
/// hooks keep theirs and writes the bridge entry without it, so the stored
/// key is the bridge's too: `--only hooks` keeps it while that entry remains,
/// and the full uninstall still removes it.
#[test]
fn an_explicit_bridge_key_is_stored_and_outlives_only_hooks_removal() {
    const KEY: &str = "aim_bridge_key_0123456789";
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = command_with_home(home.path())
            .args(args)
            .current_dir(project.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&[
        "install-mcp",
        "--client",
        "claude-code",
        "--session-aware",
        "--auth-token",
        KEY,
        "--apply",
    ]);
    run(&["install-hooks", "--agent", "claude-code", "--apply"]);
    let claude = std::fs::read_to_string(home.path().join(".claude.json")).unwrap();
    assert!(
        !claude.contains(KEY),
        "the key stayed in ~/.claude.json: {claude}"
    );
    assert!(claude.contains("mcp-bridge"), "{claude}");
    let stored = home.path().join(".ai-memory-data").join("auth-token");
    assert_eq!(std::fs::read_to_string(&stored).unwrap().trim(), KEY);

    run(&["uninstall", "--only", "hooks", "--apply", "--yes"]);
    assert!(
        stored.exists(),
        "--only hooks stranded the bridge without its key"
    );

    run(&["uninstall", "--apply", "--yes"]);
    assert!(!stored.exists(), "the full uninstall must remove the key");
}

/// FreeBuff's entry is always the session-less `mcp-bridge`, so
/// `install-mcp --client freebuff --apply --auth-token` stores the key where
/// the hooks keep theirs and writes `~/.agents/mcp.json` without an `env`
/// token, the same redirect Claude Code's and Muse's bridge entries get.
#[test]
fn an_explicit_freebuff_bridge_key_is_stored_outside_the_client_config() {
    const KEY: &str = "aim_freebuff_key_0123456789";
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = command_with_home(home.path())
            .args(args)
            .current_dir(project.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&[
        "install-mcp",
        "--client",
        "freebuff",
        "--auth-token",
        KEY,
        "--apply",
    ]);
    let config = home.path().join(".agents").join("mcp.json");
    let written = std::fs::read_to_string(&config).unwrap();
    assert!(
        !written.contains(KEY),
        "the key stayed in ~/.agents/mcp.json: {written}"
    );
    assert!(written.contains("mcp-bridge"), "{written}");
    let entry: serde_json::Value = serde_json::from_str(&written).unwrap();
    let entry = &entry["mcpServers"]["ai-memory"];
    assert_eq!(
        entry["env"].get("AI_MEMORY_AUTH_TOKEN"),
        None,
        "the entry still carries an env token: {written}"
    );
    let data_dir = home.path().join(".ai-memory-data");
    let stored = data_dir.join("auth-token");
    assert_eq!(std::fs::read_to_string(&stored).unwrap().trim(), KEY);
    let args: Vec<&str> = entry["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    let canonical = std::fs::canonicalize(&data_dir).unwrap();
    assert!(
        args.windows(2).any(|pair| pair[0] == "--data-dir"
            && std::fs::canonicalize(pair[1]).is_ok_and(|named| named == canonical)),
        "the entry does not name the data dir the key went into: {args:?}"
    );
}

/// Without `--apply` nothing is stored and nothing is written. Since
/// GHSA-6pmr-q79m-87vp item 1 the printed snippet masks the inline bearer
/// instead of carrying it verbatim, so the live key is not left in the
/// terminal; `--apply` still stores the real key (the test above). This is the
/// guard that keeps the store redirect above from reaching the print path.
#[test]
fn a_printed_freebuff_snippet_masks_the_key_and_stores_nothing() {
    const KEY: &str = "aim_freebuff_printed_0123456789";
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let output = command_with_home(home.path())
        .args(["install-mcp", "--client", "freebuff", "--auth-token", KEY])
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let snippet = String::from_utf8_lossy(&output.stdout);
    assert!(
        !snippet.contains(KEY),
        "the printed snippet leaked the live bearer: {snippet}"
    );
    assert!(
        snippet.contains("[REDACTED]"),
        "the printed snippet did not mask the bearer: {snippet}"
    );
    assert!(
        !home
            .path()
            .join(".ai-memory-data")
            .join("auth-token")
            .exists(),
        "printing stored the key"
    );
    assert!(
        !home.path().join(".agents").join("mcp.json").exists(),
        "printing wrote the client config"
    );
}

/// Meta Muse Code: `install-mcp` and `install-hooks` both merge into
/// `$XDG_CONFIG_HOME/muse/settings.json` around the user's own server and
/// hook, keeping `schema_version` and unknown keys, the MCP entry goes under
/// the legacy `mcp_servers` map the file already uses (never a second map),
/// and `uninstall` removes only ai-memory's entries.
#[test]
fn muse_install_and_uninstall_round_trip_preserves_user_entries() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let settings = home.path().join(".config/muse/settings.json");
    write_file(
        &settings,
        r#"{"schema_version":1,"theme":"dark","mcp_servers":{"other":{"transport":"stdio","command":"other-mcp","mode":"optional"}},"hooks":{"PreToolUse":[{"matcher":"bash","hooks":[{"type":"command","command":"/usr/local/bin/guard.sh","timeout":5}]}]}}"#,
    );

    for args in [
        &["install-mcp", "--client", "muse", "--apply"][..],
        &["install-hooks", "--agent", "muse", "--apply"][..],
    ] {
        let out = command_with_home(home.path()).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let installed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(installed["schema_version"], 1);
    assert_eq!(installed["theme"], "dark");
    assert!(installed.get("mcpServers").is_none(), "{installed}");
    let ours = &installed["mcp_servers"]["ai-memory"];
    assert_eq!(ours["transport"], "stdio", "{installed}");
    assert_eq!(ours["mode"], "optional");
    assert_eq!(ours["args"][1], "--agent");
    assert_eq!(ours["args"][2], "muse");
    assert_eq!(installed["mcp_servers"]["other"]["command"], "other-mcp");
    let pre = installed["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(pre.len(), 2, "{installed}");
    assert!(
        pre[1]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("--agent muse"),
        "{installed}"
    );
    assert!(installed["hooks"]["SessionEnd"].is_array(), "{installed}");

    let uninstall = command_with_home(home.path())
        .args(["uninstall", "--apply", "--yes"])
        .output()
        .unwrap();
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    let text = std::fs::read_to_string(&settings).unwrap();
    assert!(!text.contains("--agent muse"), "{text}");
    assert!(!text.contains("mcp-bridge"), "{text}");
    let removed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(removed["schema_version"], 1);
    assert_eq!(removed["theme"], "dark");
    assert_eq!(removed["mcp_servers"]["other"]["command"], "other-mcp");
    assert_eq!(
        removed["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "/usr/local/bin/guard.sh"
    );
}

/// Re-running `install-hooks --agent mcode` after an upgrade rewrites the
/// plugin manifest's `version`. The prior copy must not be left inside the
/// plugin directory: `uninstall` deletes only the two files it owns, so a
/// sibling `.bak-<ts>` would keep `plugins/ai-memory/` from being pruned.
#[test]
fn mcode_reinstall_keeps_backups_out_of_the_plugin_directory_so_uninstall_prunes_it() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let relocated = home.path().join("custom-minimax");
    let install = || {
        let out = command_with_home(home.path())
            .env("MINIMAX_DATA_DIR", &relocated)
            .args(["install-hooks", "--agent", "mcode", "--apply"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "install-hooks failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    install();
    let plugin_root = relocated.join("plugins/ai-memory");
    let manifest_path = plugin_root.join(".claude-plugin/plugin.json");

    // An install from an older release: same manifest, older version.
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["version"] = serde_json::Value::from("0.0.1");
    write_file(&manifest_path, &manifest.to_string());
    install();

    fn backups_under(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if path.is_dir() {
                backups_under(&path, out);
            } else if path.to_string_lossy().contains(".bak-") {
                out.push(path);
            }
        }
    }
    let mut stray = Vec::new();
    backups_under(&plugin_root, &mut stray);
    assert!(stray.is_empty(), "backups inside the plugin: {stray:?}");
    // The prior manifest is still recoverable, from the data dir.
    let kept = std::fs::read_dir(home.path().join(".ai-memory-data/backups/mcode-plugin"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(
        kept.iter()
            .any(|name| name.starts_with("mcode-plugin-manifest-") && name.ends_with(".json")),
        "{kept:?}"
    );

    let uninstall = command_with_home(home.path())
        .env("MINIMAX_DATA_DIR", &relocated)
        .args(["uninstall", "--apply", "--yes"])
        .output()
        .unwrap();
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    assert!(
        !plugin_root.exists(),
        "owned plugins/ai-memory directory must be pruned after an upgrade"
    );
}

#[test]
fn mcode_uninstall_removes_owned_plugin_directory_and_preserves_shared_plugin() {
    let _guard = cli_test_lock();
    let home = tempfile::tempdir().unwrap();
    let relocated = home.path().join("custom-minimax");

    // 1. Exclusively ai-memory-owned plugin under relocated MINIMAX_DATA_DIR:
    //    `uninstall` removes MCP, deletes both plugin files, and prunes
    //    `hooks/`, `.claude-plugin/`, and `plugins/ai-memory/`.
    for args in [
        &["install-mcp", "--client", "mcode", "--apply"][..],
        &["install-hooks", "--agent", "mcode", "--apply"][..],
    ] {
        let out = command_with_home(home.path())
            .env("MINIMAX_DATA_DIR", &relocated)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let mcp_path = relocated.join("mcp.json");
    let plugin_root = relocated.join("plugins/ai-memory");
    let hooks_path = plugin_root.join("hooks/hooks.json");
    let manifest_path = plugin_root.join(".claude-plugin/plugin.json");
    assert!(mcp_path.exists());
    assert!(hooks_path.exists());
    assert!(manifest_path.exists());

    let uninstall = command_with_home(home.path())
        .env("MINIMAX_DATA_DIR", &relocated)
        .args(["uninstall", "--apply", "--yes"])
        .output()
        .unwrap();
    assert!(
        uninstall.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    assert!(!hooks_path.exists());
    assert!(!manifest_path.exists());
    assert!(
        !plugin_root.exists(),
        "owned plugins/ai-memory directory must be pruned"
    );
    let mcp_after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert!(mcp_after["mcpServers"].get("ai-memory").is_none());

    // 2. Third-party hook in `hooks.json` (or custom manifest key): `uninstall`
    //    strips only ai-memory's entries and keeps `hooks.json` + `plugin.json`.
    write_file(
        &hooks_path,
        r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"/usr/local/bin/guard.sh","timeout":5}]}]}}"#,
    );
    let install = command_with_home(home.path())
        .env("MINIMAX_DATA_DIR", &relocated)
        .args(["install-hooks", "--agent", "mcode", "--apply"])
        .output()
        .unwrap();
    assert!(install.status.success());
    write_file(
        &manifest_path,
        r#"{"name":"ai-memory","version":"0.1.0","description":"shared","author":"team"}"#,
    );

    let uninstall_shared = command_with_home(home.path())
        .env("MINIMAX_DATA_DIR", &relocated)
        .args(["uninstall", "--apply", "--yes"])
        .output()
        .unwrap();
    assert!(
        uninstall_shared.status.success(),
        "shared uninstall failed: {}",
        String::from_utf8_lossy(&uninstall_shared.stderr)
    );
    assert!(hooks_path.exists(), "shared hooks.json must be preserved");
    assert!(
        manifest_path.exists(),
        "shared plugin.json must be preserved"
    );
    let hooks_text = std::fs::read_to_string(&hooks_path).unwrap();
    assert!(!hooks_text.contains("--agent mcode"), "{hooks_text}");
    let hooks_json: serde_json::Value = serde_json::from_str(&hooks_text).unwrap();
    assert_eq!(
        hooks_json["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "/usr/local/bin/guard.sh"
    );
    let manifest_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest_json["author"], "team");
}
