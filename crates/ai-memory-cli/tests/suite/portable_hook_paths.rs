//! Home-relative hook paths (#2035): `install-hooks` writes `"$HOME/..."` for
//! the binary and the data dir, and the opt-outs keep absolute paths.
//! POSIX only: Windows hooks render through the Windows branch, unchanged.

#![cfg(unix)]

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::e2e_support::hermetic;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_ai-memory")
}

/// The binary's parent directory, used as `HOME` so the exe renders as
/// `"$HOME/ai-memory"`.
fn binary_home() -> PathBuf {
    Path::new(binary()).parent().unwrap().to_path_buf()
}

fn install_hooks(
    config: &Path,
    data_dir: &Path,
    extra: &[&str],
    env: &[(&str, &str)],
) -> std::process::Output {
    let mut cmd = hermetic(binary());
    cmd.env("HOME", binary_home())
        .env("USERPROFILE", binary_home())
        .env("AI_MEMORY_DATA_DIR", data_dir)
        .args([
            "install-hooks",
            "--agent",
            "claude-code",
            "--apply",
            "--config-file",
        ])
        .arg(config);
    cmd.args(extra);
    for (key, value) in env {
        cmd.env(key, value);
    }
    let output = cmd.output().expect("run ai-memory install-hooks");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// Every `command` string in the settings file, in document order.
fn commands(config: &Path) -> Vec<String> {
    let value: Value = serde_json::from_str(&std::fs::read_to_string(config).unwrap()).unwrap();
    let mut found = Vec::new();
    collect_commands(&value, &mut found);
    found
}

fn collect_commands(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == "command" {
                    if let Some(text) = child.as_str() {
                        found.push(text.to_string());
                    }
                } else {
                    collect_commands(child, found);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect_commands(item, found)),
        _ => {}
    }
}

fn ai_memory_hook_commands(config: &Path) -> Vec<String> {
    commands(config)
        .into_iter()
        .filter(|command| command.contains("hook --event"))
        .collect()
}

fn binary_file_name() -> String {
    Path::new(binary())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// The `shell_quote` rule: bare when only `[A-Za-z0-9-_./:@%+=,]`, else single-quoted.
fn posix_quote(text: &str) -> String {
    if text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:@%+=,".contains(c))
    {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Every ai-memory hook must be exactly `<quoted exe> --data-dir <quoted data dir> hook --event …`.
fn assert_absolute_hook_commands(config: &Path, data_dir: &Path) {
    let hook_commands = ai_memory_hook_commands(config);
    assert!(!hook_commands.is_empty(), "no ai-memory hook written");
    let expected_start = format!(
        "{} --data-dir {} hook --event ",
        posix_quote(binary()),
        posix_quote(&data_dir.to_string_lossy()),
    );
    for command in &hook_commands {
        assert!(command.starts_with(&expected_start), "{command}");
    }
}

#[test]
fn install_hooks_writes_home_relative_exe() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("settings.json");
    install_hooks(&config, &dir.path().join("data"), &[], &[]);

    let hook_commands = ai_memory_hook_commands(&config);
    assert!(!hook_commands.is_empty(), "no ai-memory hook written");
    let expected_start = format!("\"$HOME/{}\" ", binary_file_name());
    for command in &hook_commands {
        assert!(command.starts_with(&expected_start), "{command}");
    }
}

#[test]
fn install_hooks_reapply_is_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("settings.json");
    let data_dir = dir.path().join("data");
    install_hooks(&config, &data_dir, &[], &[]);
    let first_bytes = std::fs::read(&config).unwrap();
    let first_count = ai_memory_hook_commands(&config).len();

    install_hooks(&config, &data_dir, &[], &[]);

    assert_eq!(std::fs::read(&config).unwrap(), first_bytes);
    assert_eq!(ai_memory_hook_commands(&config).len(), first_count);
}

#[test]
fn install_hooks_replaces_handwritten_home_command() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("settings.json");
    let handwritten = "$HOME/.local/share/ai-memory/native-runner/ai-memory --data-dir $HOME/.local/share/ai-memory hook --event stop --agent claude-code --server-url http://127.0.0.1:49374";
    let seeded = serde_json::json!({
        "hooks": {
            "Stop": [{ "hooks": [{ "type": "command", "command": handwritten }] }]
        }
    });
    std::fs::write(&config, serde_json::to_string_pretty(&seeded).unwrap()).unwrap();

    install_hooks(&config, &dir.path().join("data"), &[], &[]);

    let stop_commands: Vec<String> = ai_memory_hook_commands(&config)
        .into_iter()
        .filter(|command| command.contains("hook --event stop"))
        .collect();
    // The handwritten command is recognized and replaced: every `--event stop`
    // command is now the canonical home-relative installed form, and the
    // handwritten native-runner path is gone. The stop command legitimately
    // appears under more than one event key (Stop plus the abnormal-end
    // StopFailure/Interrupt keys that run the same handler), so assert the
    // replacement invariant rather than a single occurrence.
    assert!(!stop_commands.is_empty(), "no stop hook written");
    let expected_start = format!("\"$HOME/{}\" ", binary_file_name());
    for command in &stop_commands {
        assert!(command.starts_with(&expected_start), "{command}");
        assert!(
            !command.contains("native-runner"),
            "handwritten command survived: {command}"
        );
    }
}

#[test]
fn install_hooks_absolute_paths_flag_writes_absolute_exe() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("settings.json");
    install_hooks(
        &config,
        &dir.path().join("data"),
        &["--absolute-paths"],
        &[],
    );

    assert_absolute_hook_commands(&config, &dir.path().canonicalize().unwrap().join("data"));
}

#[test]
fn install_hooks_env_opt_out_writes_absolute_exe() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("settings.json");
    install_hooks(
        &config,
        &dir.path().join("data"),
        &[],
        &[("AI_MEMORY_HOOK_ABSOLUTE_PATHS", "1")],
    );

    assert_absolute_hook_commands(&config, &dir.path().canonicalize().unwrap().join("data"));
}

/// Homebrew `bin/ai-memory` execs `<prefix>/Cellar/ai-memory/<ver>/libexec/ai-memory`
/// (#2591). Running `install-hooks --apply` and `install-mcp --stdio-bridge --apply`
/// from that Cellar binary must replace stale older Cellar entries in-place with
/// `<prefix>/opt/ai-memory/libexec/ai-memory`, preserve `--data-dir` and
/// third-party hooks, stay idempotent on re-run, and leave plugin-managed
/// agents alone in `setup`.
#[test]
fn homebrew_cellar_install_hooks_and_mcp_repair_to_opt_symlink_idempotently() {
    use std::os::unix::fs::symlink;

    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let home = root.join("home");
    let data_dir = root.join("custom-data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    let brew_prefix = root.join("opt/homebrew");
    let cellar_libexec = brew_prefix.join("Cellar/ai-memory/3.6.7/libexec");
    std::fs::create_dir_all(&cellar_libexec).unwrap();
    let cellar_exe = cellar_libexec.join("ai-memory");
    std::fs::hard_link(binary(), &cellar_exe)
        .or_else(|_| std::fs::copy(binary(), &cellar_exe).map(|_| ()))
        .expect("stage Cellar ai-memory binary");
    symlink(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../hooks"),
        cellar_libexec.join("hooks"),
    )
    .unwrap();
    std::fs::create_dir_all(brew_prefix.join("opt")).unwrap();
    symlink(
        "../Cellar/ai-memory/3.6.7",
        brew_prefix.join("opt/ai-memory"),
    )
    .unwrap();

    let opt_exe = brew_prefix.join("opt/ai-memory/libexec/ai-memory");
    let stale_cellar_exe = brew_prefix.join("Cellar/ai-memory/3.6.1/libexec/ai-memory");

    // Seed stale 3.6.1 Cellar hooks alongside a third-party PostToolUse hook.
    let claude_settings = home.join(".claude/settings.json");
    std::fs::create_dir_all(claude_settings.parent().unwrap()).unwrap();
    let stale_stop = format!(
        "{} --data-dir {} hook --event stop --agent claude-code --server-url http://127.0.0.1:49374",
        posix_quote(&stale_cellar_exe.to_string_lossy()),
        posix_quote(&data_dir.to_string_lossy()),
    );
    let third_party = "/usr/local/bin/third-party-audit --strict";
    let seeded_hooks = serde_json::json!({
        "hooks": {
            "Stop": [{ "hooks": [{ "type": "command", "command": stale_stop }] }],
            "PostToolUse": [{ "hooks": [{ "type": "command", "command": third_party }] }]
        }
    });
    std::fs::write(
        &claude_settings,
        serde_json::to_string_pretty(&seeded_hooks).unwrap(),
    )
    .unwrap();

    // Seed stale 3.6.1 Cellar mcp-bridge command.
    let mcp_config = home.join(".claude.json");
    let seeded_mcp = serde_json::json!({
        "mcpServers": {
            "ai-memory": {
                "type": "stdio",
                "command": stale_cellar_exe.to_string_lossy(),
                "args": ["--data-dir", data_dir.to_string_lossy(), "mcp-bridge", "--server-url", "http://127.0.0.1:49374"]
            }
        }
    });
    std::fs::write(
        &mcp_config,
        serde_json::to_string_pretty(&seeded_mcp).unwrap(),
    )
    .unwrap();

    let run_cellar = |args: &[&str], target_home: &Path| -> std::process::Output {
        let mut cmd = hermetic(cellar_exe.to_str().unwrap());
        cmd.env("HOME", target_home)
            .env("USERPROFILE", target_home)
            .arg("--data-dir")
            .arg(&data_dir)
            .args(args);
        let out = cmd.output().expect("run Cellar ai-memory");
        assert!(
            out.status.success(),
            "Cellar command {args:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    run_cellar(
        &[
            "install-hooks",
            "--agent",
            "claude-code",
            "--apply",
            "--config-file",
            claude_settings.to_str().unwrap(),
        ],
        &home,
    );
    let first_hooks_text = std::fs::read_to_string(&claude_settings).unwrap();
    assert!(
        !first_hooks_text.contains("Cellar/ai-memory"),
        "stale or current Cellar path leaked into settings.json:\n{first_hooks_text}"
    );
    let all_cmds = commands(&claude_settings);
    assert!(
        all_cmds.iter().any(|c| c == third_party),
        "third-party hook must survive repair: {all_cmds:?}"
    );
    let our_cmds = ai_memory_hook_commands(&claude_settings);
    assert!(!our_cmds.is_empty());
    let expected_prefix = format!(
        "{} --data-dir {} hook --event ",
        posix_quote(&opt_exe.to_string_lossy()),
        posix_quote(&data_dir.to_string_lossy()),
    );
    for cmd in &our_cmds {
        assert!(
            cmd.starts_with(&expected_prefix),
            "expected opt/ai-memory hook prefix {expected_prefix:?}, got {cmd:?}"
        );
    }

    // Re-applying from the Cellar binary is idempotent (no duplicate entries).
    run_cellar(
        &[
            "install-hooks",
            "--agent",
            "claude-code",
            "--apply",
            "--config-file",
            claude_settings.to_str().unwrap(),
        ],
        &home,
    );
    assert_eq!(
        std::fs::read_to_string(&claude_settings).unwrap(),
        first_hooks_text,
        "second install-hooks --apply must be idempotent"
    );

    // install-mcp --session-aware --apply repairs stale Cellar command to opt/ai-memory too.
    run_cellar(
        &[
            "install-mcp",
            "--client",
            "claude-code",
            "--session-aware",
            "--apply",
            "--config-file",
            mcp_config.to_str().unwrap(),
        ],
        &home,
    );
    let first_mcp_text = std::fs::read_to_string(&mcp_config).unwrap();
    assert!(
        !first_mcp_text.contains("Cellar/ai-memory"),
        "Cellar path leaked into MCP config:\n{first_mcp_text}"
    );
    let mcp_json: Value = serde_json::from_str(&first_mcp_text).unwrap();
    assert_eq!(
        mcp_json["mcpServers"]["ai-memory"]["command"].as_str(),
        Some(opt_exe.to_str().unwrap())
    );
    let bridge_args: Vec<&str> = mcp_json["mcpServers"]["ai-memory"]["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        bridge_args
            .windows(2)
            .any(|w| w == ["--data-dir", data_dir.to_str().unwrap()]),
        "MCP bridge args must preserve --data-dir; got {bridge_args:?}"
    );
    run_cellar(
        &[
            "install-mcp",
            "--client",
            "claude-code",
            "--session-aware",
            "--apply",
            "--config-file",
            mcp_config.to_str().unwrap(),
        ],
        &home,
    );
    assert_eq!(
        std::fs::read_to_string(&mcp_config).unwrap(),
        first_mcp_text,
        "second install-mcp --session-aware --apply must be idempotent"
    );

    // Control: when the Claude Code marketplace plugin is enabled, `setup`
    // recognizes it as plugin-managed instead of layering raw opt/ hooks over it.
    let plugin_home = root.join("plugin-home");
    std::fs::create_dir_all(plugin_home.join(".claude/projects")).unwrap();
    std::fs::create_dir_all(plugin_home.join(".claude/plugins")).unwrap();
    std::fs::write(
        plugin_home.join(".claude/plugins/installed_plugins.json"),
        r#"{"version":2,"plugins":{"ai-memory@ai-memory":[{"scope":"user","version":"3.6.7"}]}}"#,
    )
    .unwrap();
    let plugin_settings = plugin_home.join(".claude/settings.json");
    let initial_plugin_settings = r#"{"enabledPlugins":{"ai-memory@ai-memory":true}}"#;
    std::fs::write(&plugin_settings, initial_plugin_settings).unwrap();

    let plan_out = run_cellar(&["setup", "--plan", "--json"], &plugin_home);
    let plan_json: Value = serde_json::from_slice(&plan_out.stdout).unwrap();
    let claude_entry = plan_json["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == "claude-code")
        .expect("claude-code in setup plan");
    assert_eq!(claude_entry["wiring"], "plugin");
    assert_eq!(
        std::fs::read_to_string(&plugin_settings).unwrap(),
        initial_plugin_settings
    );
}
