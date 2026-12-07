use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

fn fixture() -> (tempfile::TempDir, DisconnectProfileArgs) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().canonicalize().unwrap().join("selected");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("settings.json"), r#"{"keep":"user-value","hooks":{"Stop":[{"hooks":[{"type":"command","command":"ai-memory hook --event stop --agent claude-code --server-url http://localhost:49374"},{"type":"command","command":"echo third-party"}]}]}}"#).unwrap();
    std::fs::write(path.join(".claude.json"), r#"{"mcpServers":{"ai-memory":{"type":"http","url":"http://127.0.0.1:49374/mcp"},"other":{"url":"https://example.invalid/mcp"}},"unrelated":"preserved"}"#).unwrap();
    std::fs::write(
        path.join("CLAUDE.md"),
        "User instruction\n<!-- ai-memory:start -->\nmanaged routing\n<!-- ai-memory:end -->\n",
    )
    .unwrap();
    for skill in MANAGED_SKILLS {
        let file = path.join("skills").join(skill.relative_path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, skill.content).unwrap();
    }
    for name in ["auth-sentinel", "data-sentinel", "service-sentinel"] {
        std::fs::write(temp.path().join(name), "synthetic-unchanged").unwrap();
    }
    std::fs::create_dir(temp.path().join("neighbor")).unwrap();
    std::fs::write(
        temp.path().join("neighbor/settings.json"),
        "neighbor-unchanged",
    )
    .unwrap();
    let args = DisconnectProfileArgs {
        agent: "claude-code".into(),
        config_dir: path,
        mcp_url: crate::config::DEFAULT_MCP_URL.into(),
        json: true,
        apply: false,
        yes: false,
        expected_plan_digest: None,
    };
    (temp, args)
}

fn confirm(args: &mut DisconnectProfileArgs) {
    let plan = super::super::execute(args);
    assert_eq!(plan.status, "planned", "{plan:?}");
    args.expected_plan_digest = plan.plan_digest;
    args.apply = true;
    args.yes = true;
}

#[test]
fn successful_disconnect_preserves_neighbors_data_auth_service_and_repeats() {
    let (temp, mut args) = fixture();
    confirm(&mut args);
    let result = super::super::execute(&args);
    assert_eq!(result.status, "applied", "{result:?}");
    assert_eq!(result.completed.len(), 3 + MANAGED_SKILLS.len());
    let settings = std::fs::read_to_string(args.config_dir.join("settings.json")).unwrap();
    assert!(!settings.contains("ai-memory"));
    assert!(settings.contains("third-party"));
    let mcp = std::fs::read_to_string(args.config_dir.join(".claude.json")).unwrap();
    assert!(!mcp.contains("ai-memory"));
    assert!(mcp.contains("https://example.invalid/mcp"));
    for name in ["auth-sentinel", "data-sentinel", "service-sentinel"] {
        assert_eq!(
            std::fs::read_to_string(temp.path().join(name)).unwrap(),
            "synthetic-unchanged"
        );
    }
    assert_eq!(
        std::fs::read_to_string(temp.path().join("neighbor/settings.json")).unwrap(),
        "neighbor-unchanged"
    );
    let recovery = args.config_dir.join(result.recovery_dir.unwrap());
    assert_eq!(
        std::fs::metadata(&recovery).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(
        std::fs::read_to_string(recovery.join("0.original"))
            .unwrap()
            .contains("ai-memory")
    );
    args.apply = false;
    args.yes = false;
    args.expected_plan_digest = None;
    let preview = super::super::execute(&args);
    assert_eq!(preview.status, "noop", "{preview:?}");
    assert_eq!(preview.plan_digest.as_ref().unwrap().len(), 64);
    args.apply = true;
    args.yes = true;
    args.expected_plan_digest = preview.plan_digest;
    assert_eq!(super::super::execute(&args).status, "noop");
}

#[test]
fn digest_drift_refuses_before_mutation() {
    let (_temp, mut args) = fixture();
    confirm(&mut args);
    std::fs::write(args.config_dir.join("CLAUDE.md"), "a new instruction").unwrap();
    let report = super::super::execute(&args);
    assert_eq!(report.status, "rejected");
    assert_eq!(report.reason.as_deref(), Some("plan-digest-mismatch"));
    assert!(
        std::fs::read_to_string(args.config_dir.join("settings.json"))
            .unwrap()
            .contains("ai-memory")
    );
    assert!(report.recovery_dir.is_none());
}

#[test]
fn aliases_symlinks_hardlinks_and_unmanaged_skills_refuse() {
    for layout in [
        "root-link",
        "ancestor-link",
        "settings-link",
        "settings-hardlink",
        "skill-link",
        "unmanaged-skill",
        "plugins",
    ] {
        let (temp, mut args) = fixture();
        match layout {
            "root-link" => {
                let alias = temp.path().canonicalize().unwrap().join("alias");
                symlink(&args.config_dir, &alias).unwrap();
                args.config_dir = alias;
            }
            "ancestor-link" => {
                let alias = temp.path().canonicalize().unwrap().join("alias");
                symlink(temp.path().canonicalize().unwrap(), &alias).unwrap();
                args.config_dir = alias.join("selected");
            }
            "settings-link" => {
                std::fs::remove_file(args.config_dir.join("settings.json")).unwrap();
                symlink(
                    temp.path().join("neighbor/settings.json"),
                    args.config_dir.join("settings.json"),
                )
                .unwrap();
            }
            "settings-hardlink" => {
                std::fs::hard_link(
                    args.config_dir.join("settings.json"),
                    temp.path().join("shared"),
                )
                .unwrap();
            }
            "skill-link" => {
                let path = args
                    .config_dir
                    .join("skills")
                    .join(MANAGED_SKILLS[0].relative_path);
                std::fs::remove_file(&path).unwrap();
                symlink(temp.path().join("neighbor/settings.json"), path).unwrap();
            }
            "unmanaged-skill" => {
                std::fs::write(
                    args.config_dir
                        .join("skills")
                        .join(MANAGED_SKILLS[0].relative_path),
                    "user-authored",
                )
                .unwrap();
            }
            "plugins" => {
                std::fs::create_dir(args.config_dir.join("plugins")).unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(super::super::execute(&args).status, "rejected", "{layout}");
        assert_eq!(
            std::fs::read_to_string(temp.path().join("neighbor/settings.json")).unwrap(),
            "neighbor-unchanged"
        );
    }
}

#[test]
fn participating_writer_lock_refuses_without_removal() {
    let (_temp, mut args) = fixture();
    confirm(&mut args);
    let lock = std::fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(args.config_dir.join(".ai-memory-disconnect.lock"))
        .unwrap();
    lock.set_permissions(std::fs::Permissions::from_mode(0o600))
        .unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    let report = super::super::execute(&args);
    assert_eq!(report.reason.as_deref(), Some("profile-busy"));
    assert!(report.recovery_dir.is_none());
}

#[test]
fn partial_failure_keeps_original_and_fresh_preview_recovers_remaining_work() {
    let (_temp, mut args) = fixture();
    let root = root(&args.config_dir).unwrap();
    let (digest, files) = plan(&root, &args.config_dir, &args.mcp_url).unwrap();
    let mut report = Report::new(&args);
    report.plan_digest = Some(digest);
    let failure = apply(
        &root,
        &args.config_dir,
        files,
        &mut report,
        &mut |index, phase| {
            if index == 1 && phase == "before" {
                Err("injected-failure")
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(failure, Err("injected-failure"));
    assert_eq!(report.completed, ["settings.json"]);
    assert!(
        std::fs::read_to_string(
            args.config_dir
                .join(report.recovery_dir.unwrap())
                .join("0.original")
        )
        .unwrap()
        .contains("ai-memory")
    );
    confirm(&mut args);
    assert_eq!(super::super::execute(&args).status, "applied");
}

#[test]
fn ancestor_swap_after_plan_never_modifies_neighbor() {
    let (temp, args) = fixture();
    let root = root(&args.config_dir).unwrap();
    let (_, files) = plan(&root, &args.config_dir, &args.mcp_url).unwrap();
    let mut report = Report::new(&args);
    let result = apply(
        &root,
        &args.config_dir,
        files,
        &mut report,
        &mut |index, phase| {
            if index == 0 && phase == "before" {
                std::fs::rename(&args.config_dir, temp.path().join("moved")).unwrap();
                symlink(temp.path().join("neighbor"), &args.config_dir).unwrap();
            }
            Ok(())
        },
    );
    assert!(result.is_err());
    assert_eq!(
        std::fs::read_to_string(temp.path().join("neighbor/settings.json")).unwrap(),
        "neighbor-unchanged"
    );
    assert!(
        std::fs::read_to_string(temp.path().join("moved/settings.json"))
            .unwrap()
            .contains("ai-memory")
    );
}

#[test]
fn external_writer_between_validation_and_swap_is_retained_not_rolled_back() {
    let (_temp, args) = fixture();
    let root = root(&args.config_dir).unwrap();
    let (_, files) = plan(&root, &args.config_dir, &args.mcp_url).unwrap();
    let mut report = Report::new(&args);
    let failure = apply(
        &root,
        &args.config_dir,
        files,
        &mut report,
        &mut |index, phase| {
            if index == 0 && phase == "verified" {
                std::fs::write(
                    args.config_dir.join("settings.json"),
                    "external-writer-version",
                )
                .unwrap();
            }
            if index == 0 && phase == "committed" {
                std::fs::write(
                    args.config_dir.join("settings.json"),
                    "second-writer-version",
                )
                .unwrap();
            }
            Ok(())
        },
    );
    assert_eq!(failure, Err("concurrent-edit-preserved"));
    assert_eq!(
        std::fs::read_to_string(args.config_dir.join("settings.json")).unwrap(),
        "second-writer-version"
    );
    assert_eq!(
        std::fs::read_to_string(
            args.config_dir
                .join(report.recovery_dir.unwrap())
                .join("0.original")
        )
        .unwrap(),
        "external-writer-version"
    );
}

#[test]
fn crash_after_exchange_keeps_published_wiring_and_recovery_bytes() {
    let (_temp, mut args) = fixture();
    let root = root(&args.config_dir).unwrap();
    let (_, files) = plan(&root, &args.config_dir, &args.mcp_url).unwrap();
    let mut report = Report::new(&args);
    let result = apply(
        &root,
        &args.config_dir,
        files,
        &mut report,
        &mut |_, phase| {
            if phase == "committed" {
                Err("injected-interruption")
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(result, Err("injected-interruption"));
    assert!(
        !std::fs::read_to_string(args.config_dir.join("settings.json"))
            .unwrap()
            .contains("ai-memory")
    );
    assert!(
        std::fs::read_to_string(
            args.config_dir
                .join(report.recovery_dir.unwrap())
                .join("0.original")
        )
        .unwrap()
        .contains("ai-memory")
    );
    confirm(&mut args);
    assert_eq!(super::super::execute(&args).status, "applied");
}

#[test]
fn legacy_hook_signature_and_custom_mcp_endpoint_are_removed() {
    let (_temp, mut args) = fixture();
    std::fs::write(args.config_dir.join("settings.json"), r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"AI_MEMORY_HOOK_URL=http://127.0.0.1:49374/hook /synthetic/hooks/claude-code/stop.sh"}]}]}}"#).unwrap();
    args.mcp_url = "https://memory.example.invalid/mcp".into();
    std::fs::write(
        args.config_dir.join(".claude.json"),
        format!(
            r#"{{"mcpServers":{{"ai-memory":{{"type":"http","url":"{}"}}}}}}"#,
            args.mcp_url
        ),
    )
    .unwrap();
    confirm(&mut args);
    assert_eq!(super::super::execute(&args).status, "applied");
    assert!(
        !std::fs::read_to_string(args.config_dir.join(".claude.json"))
            .unwrap()
            .contains("memory.example")
    );
    assert!(
        !std::fs::read_to_string(args.config_dir.join("settings.json"))
            .unwrap()
            .contains("AI_MEMORY_HOOK_URL")
    );
}

#[test]
fn concurrent_confirmed_applies_have_only_one_winner() {
    let (_temp, mut args) = fixture();
    confirm(&mut args);
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            super::super::execute(&args)
        });
        let second = scope.spawn(|| {
            barrier.wait();
            super::super::execute(&args)
        });
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(
        results
            .iter()
            .filter(|result| result.status == "applied")
            .count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results
            .iter()
            .filter(|result| result.status == "rejected")
            .count(),
        1,
        "{results:?}"
    );
}

#[test]
fn interrupted_stage_is_distinguished_from_original_by_manifest_hashes() {
    let (_temp, mut args) = fixture();
    let root = root(&args.config_dir).unwrap();
    let (_, files) = plan(&root, &args.config_dir, &args.mcp_url).unwrap();
    let mut report = Report::new(&args);
    let result = apply(
        &root,
        &args.config_dir,
        files,
        &mut report,
        &mut |_, phase| {
            if phase == "staged" {
                Err("injected-interruption")
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(result, Err("injected-interruption"));
    let recovery = args.config_dir.join(report.recovery_dir.unwrap());
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(recovery.join("manifest.json")).unwrap()).unwrap();
    let entry = &manifest["operations"][0];
    let staged = std::fs::read(recovery.join("0.original")).unwrap();
    assert_eq!(
        entry["replacement_sha256"],
        format!("{:x}", Sha256::digest(staged))
    );
    assert_eq!(
        entry["original_sha256"],
        format!(
            "{:x}",
            Sha256::digest(std::fs::read(args.config_dir.join("settings.json")).unwrap())
        )
    );
    assert_ne!(entry["original_sha256"], entry["replacement_sha256"]);
    confirm(&mut args);
    assert_eq!(super::super::execute(&args).status, "applied");
}

#[test]
fn echoed_commented_and_compound_hook_signatures_never_authorize_removal() {
    let native =
        "ai-memory hook --event stop --agent claude-code --server-url http://127.0.0.1:49374";
    for command in [
        format!("echo '{native}'"),
        format!("# {native}"),
        format!("{native}; echo keep"),
        "echo AI_MEMORY_HOOK_URL=http://127.0.0.1:49374 /hooks/claude-code/stop.sh".to_string(),
    ] {
        let (_temp, args) = fixture();
        let settings = serde_json::json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":command},{"type":"command","command":native}]}]}}).to_string();
        std::fs::write(args.config_dir.join("settings.json"), &settings).unwrap();
        let report = super::super::execute(&args);
        assert_eq!(report.status, "rejected", "{command}: {report:?}");
        assert_eq!(
            std::fs::read_to_string(args.config_dir.join("settings.json")).unwrap(),
            settings
        );
    }
    let (_temp, mut control) = fixture();
    confirm(&mut control);
    assert_eq!(super::super::execute(&control).status, "applied");
}

#[test]
fn a_fenced_skill_marker_does_not_claim_user_authored_content() {
    let (_temp, args) = fixture();
    let skill_path = args
        .config_dir
        .join("skills")
        .join(MANAGED_SKILLS[0].relative_path);
    let custom = "---\nname: ai-memory-retrieval\n---\n# My own instructions\n\nExample only:\n```html\n<!-- ai-memory-managed: routing-skill -->\n```\nKeep this user content.\n";
    std::fs::write(&skill_path, custom).unwrap();
    let report = super::super::execute(&args);
    assert_eq!(report.status, "rejected");
    assert_eq!(report.reason.as_deref(), Some("unmanaged-skill"));
    assert_eq!(std::fs::read_to_string(skill_path).unwrap(), custom);
    for skill in MANAGED_SKILLS {
        assert!(owned_skill(
            &format!("skills/{}", skill.relative_path),
            skill.content
        ));
    }
}

#[test]
fn generated_quoted_paths_and_historical_skill_headers_remain_supported() {
    for command in [
        "'/opt/memory tools/ai-memory' --data-dir '/tmp/synthetic data' hook --event stop --agent claude-code --server-url http://127.0.0.1:49374 --capture-assistant",
        "\"$HOME/.local/bin/ai-memory\" --data-dir \"$HOME/.local/share/ai-memory\" hook --event session-start --agent claude-code --server-url https://memory.example.invalid --project-strategy git-remote",
    ] {
        assert!(super::super::owned_hook(command), "{command}");
    }
    // v3.5.1 used the same name/frontmatter/marker boundary; skill body changes
    // are deliberately not interpreted as ownership metadata.
    let historical = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/disconnect-profile-skill-v3.5.1.md"
    ));
    assert!(owned_skill(
        "skills/ai-memory-retrieval/SKILL.md",
        historical
    ));
}

#[test]
fn instruction_examples_do_not_authorize_block_removal() {
    for fence in ["```html", "~~~~html", "<pre>"] {
        let (_temp, args) = fixture();
        let close = if fence == "<pre>" {
            "</pre>"
        } else if fence.starts_with('~') {
            "~~~~"
        } else {
            "```"
        };
        let quoted = format!(
            "User documentation\n\n{fence}\n<!-- ai-memory:start -->\nexample only\n<!-- ai-memory:end -->\n{close}\n"
        );
        std::fs::write(args.config_dir.join("CLAUDE.md"), &quoted).unwrap();
        let report = super::super::execute(&args);
        assert_eq!(report.status, "rejected", "{fence}: {report:?}");
        assert_eq!(
            std::fs::read_to_string(args.config_dir.join("CLAUDE.md")).unwrap(),
            quoted
        );
    }
    for body in [
        ai_memory_core::SNIPPET_BODY,
        ai_memory_core::COMPACT_SNIPPET_BODY,
    ] {
        let (_temp, mut control) = fixture();
        std::fs::write(
            control.config_dir.join("CLAUDE.md"),
            format!(
                "User instructions\n<!-- ai-memory:start -->\n{}\n<!-- ai-memory:end -->\n",
                body.trim()
            ),
        )
        .unwrap();
        confirm(&mut control);
        assert_eq!(super::super::execute(&control).status, "applied");
    }
}

#[test]
fn a_native_command_in_an_unknown_handler_shape_is_refused() {
    let (_temp, args) = fixture();
    let content = serde_json::json!({"hooks":{"Stop":[{"hooks":[{
        "type":"command", "command":"ai-memory hook --event stop --agent claude-code --server-url http://127.0.0.1:49374", "args":["custom"],
    }]}]}}).to_string();
    std::fs::write(args.config_dir.join("settings.json"), &content).unwrap();
    assert_eq!(super::super::execute(&args).status, "rejected");
    assert_eq!(
        std::fs::read_to_string(args.config_dir.join("settings.json")).unwrap(),
        content
    );
}
