//! `install-hooks --agent cline --scope project` targets the checkout's
//! `.cline/hooks`, as `--help` and the install guide say (#3280).

use std::fs;
use std::path::Path;
use std::process::Output;

use crate::e2e_support::hermetic;

const TOKEN: &str = "cline-scope-secret-token";

fn install_hooks(home: &Path, checkout: &Path, args: &[&str]) -> Output {
    hermetic(env!("CARGO_BIN_EXE_ai-memory"))
        .env("HOME", home)
        .env("USERPROFILE", home)
        // Keep the contributor's global git excludes out of the ignore check.
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .arg("--data-dir")
        .arg(home.join("data"))
        .arg("install-hooks")
        .args(args)
        .current_dir(checkout)
        .output()
        .unwrap()
}

#[test]
fn cline_project_scope_previews_and_applies_into_the_checkout_only() {
    let home = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir().unwrap();
    let local = checkout.path().join(".cline").join("hooks");
    let global = home.path().join(".cline").join("hooks");
    let extension = if cfg!(windows) { "ps1" } else { "sh" };

    let preview = install_hooks(
        home.path(),
        checkout.path(),
        &["--agent", "cline", "--scope", "project"],
    );
    assert!(preview.status.success(), "{preview:?}");
    let stdout = String::from_utf8_lossy(&preview.stdout);
    assert!(stdout.contains(".cline"), "{stdout}");
    assert!(!local.exists(), "a preview must not write hook files");

    let apply = install_hooks(
        home.path(),
        checkout.path(),
        &[
            "--agent",
            "cline",
            "--scope",
            "project",
            "--server-url",
            "http://memory.example:49374",
            "--auth-token",
            TOKEN,
            "--apply",
        ],
    );
    assert!(apply.status.success(), "{apply:?}");
    for event in [
        "TaskStart",
        "TaskResume",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "TaskComplete",
        "TaskCancel",
        "TaskError",
        "SessionShutdown",
    ] {
        let script = fs::read_to_string(local.join(format!("{event}.{extension}"))).unwrap();
        assert!(script.contains("'--agent' 'cline'"), "{event}: {script}");
        assert!(script.contains("memory.example:49374"), "{event}: {script}");
        // A checkout can be committed: the bearer stays in the data dir.
        assert!(!script.contains(TOKEN), "{event} embeds the bearer");
    }
    assert!(
        !global.exists(),
        "project scope must leave ~/.cline/hooks alone"
    );
}

/// The checkout's `.cline/hooks` carries machine-specific hook commands, so
/// project scope warns until git ignores it, as it does for Claude Code's
/// `.claude/settings.local.json`; the rule it suggests silences the warning.
#[test]
fn cline_project_scope_warns_until_the_hook_directory_is_git_ignored() {
    let home = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir().unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(checkout.path())
        .status()
        .unwrap();
    assert!(init.success(), "git init failed");
    let apply = || {
        install_hooks(
            home.path(),
            checkout.path(),
            &["--agent", "cline", "--scope", "project", "--apply"],
        )
    };
    const WARNING: &str = "is not ignored by git";

    let unignored = apply();
    let stderr = String::from_utf8_lossy(&unignored.stderr);
    assert!(unignored.status.success(), "{unignored:?}");
    assert!(stderr.contains(WARNING), "no ignore rule yet: {stderr}");
    assert!(stderr.contains("**/.cline/hooks/"), "{stderr}");

    fs::write(checkout.path().join(".gitignore"), "**/.cline/hooks/\n").unwrap();
    let ignored = apply();
    let stderr = String::from_utf8_lossy(&ignored.stderr);
    assert!(ignored.status.success(), "{ignored:?}");
    assert!(!stderr.contains(WARNING), "{stderr}");
}

#[test]
fn project_scope_is_still_refused_for_agents_without_a_project_hook_file() {
    let home = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir().unwrap();
    let refused = install_hooks(
        home.path(),
        checkout.path(),
        &["--agent", "gemini-cli", "--scope", "project", "--apply"],
    );
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("--scope project"),
        "{refused:?}"
    );
    assert!(fs::read_dir(checkout.path()).unwrap().next().is_none());
}
