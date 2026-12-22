use std::fs;

use crate::e2e_support::hermetic;

#[cfg(unix)]
#[test]
fn first_install_under_a_symlink_keeps_the_same_data_dir_on_reapply() {
    for installer in [
        ["install-hooks", "--agent", "hermes"],
        ["install-mcp", "--client", "hermes"],
    ] {
        let home = tempfile::tempdir().unwrap();
        let link = home.path().join("link");
        std::os::unix::fs::symlink(home.path(), &link).unwrap();
        let profile = link.join("new-profile");
        let apply = || {
            let out = hermetic(env!("CARGO_BIN_EXE_ai-memory"))
                .env("HERMES_HOME", &profile)
                .arg("--data-dir")
                .arg(profile.join("ai-memory-client"))
                .args(installer)
                .arg("--apply")
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            fs::read(profile.join("config.yaml")).unwrap()
        };
        let first = apply();
        assert_eq!(apply(), first);
    }
}

#[test]
fn hermes_installers_share_one_config_without_changing_other_entries_or_approvals() {
    let home = tempfile::tempdir().unwrap();
    let profile = home.path().join("profiles").join("work");
    fs::create_dir_all(&profile).unwrap();
    let file = profile.join("config.yaml");
    let original = "# Personal settings\nhooks_auto_accept: false\nhooks:\n  pre_tool_call:\n  - command: log-first\n    timeout: 7\nmcp_servers:\n  search:\n    command: keep-me\n";
    fs::write(&file, original).unwrap();
    let run = |args: &[&str]| {
        let out = hermetic(env!("CARGO_BIN_EXE_ai-memory"))
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("HERMES_HOME", &profile)
            .arg("--data-dir")
            .arg(home.path().join("data dir"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        fs::read_to_string(&file).unwrap()
    };
    let hooks = ["install-hooks", "--agent", "hermes", "--apply"];
    let mcp = ["install-mcp", "--client", "hermes", "--apply"];
    assert_eq!(run(&hooks[..3]), original);
    assert_eq!(run(&mcp[..3]), original);
    let first = run(&hooks);
    assert_eq!(first.matches("--agent hermes").count(), 6);
    let both = run(&mcp);
    assert!(both.contains("mcp-bridge"));
    assert!(both.contains("--no-session-id"));
    assert!(both.contains("# Personal settings\nhooks_auto_accept: false"));
    assert!(both.contains("  - command: log-first\n    timeout: 7"));
    assert!(both.contains("  search:\n    command: keep-me"));
    assert_eq!(run(&mcp), both);
    assert_eq!(run(&hooks), both);
    assert!(!profile.join("shell-hooks-allowlist.json").exists());
    let backups: Vec<_> = fs::read_dir(&profile)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p != &file)
        .map(|p| fs::read_to_string(p).unwrap())
        .collect();
    assert_eq!(backups.len(), 2);
    assert!(backups.contains(&original.to_owned()));
    assert!(backups.contains(&first));
}

#[test]
fn preview_and_apply_use_the_selected_profiles_plugin() {
    let home = tempfile::tempdir().unwrap();
    let profile = home.path().join("other");
    let file = profile.join("config.yaml");
    fs::create_dir_all(profile.join("plugins/ai-memory")).unwrap();
    let run = |extra: &[&str]| {
        hermetic(env!("CARGO_BIN_EXE_ai-memory"))
            .env("HERMES_HOME", home.path())
            .arg("--data-dir")
            .arg(home.path().join("data"))
            .args(["install-hooks", "--agent", "hermes", "--config-file"])
            .arg(&file)
            .args(extra)
            .output()
            .unwrap()
    };
    let preview = run(&[]);
    assert!(preview.status.success(), "{preview:?}");
    assert!(!file.exists());
    let apply = run(&["--apply"]);
    assert!(apply.status.success(), "{apply:?}");
    let installed = fs::read_to_string(&file).unwrap();
    assert_eq!(installed.matches("--agent hermes").count(), 2);
    assert!(
        String::from_utf8(preview.stdout)
            .unwrap()
            .contains(&installed)
    );

    // The plugin may have been installed after a full lifecycle install.
    let stale = installed.replace("pre_tool_call:", "on_session_start:");
    fs::write(&file, &stale).unwrap();
    let refused = run(&["--apply"]);
    assert!(!refused.status.success(), "{refused:?}");
    assert_eq!(fs::read_to_string(&file).unwrap(), stale);
}
