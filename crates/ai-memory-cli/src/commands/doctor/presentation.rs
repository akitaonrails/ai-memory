//! Human report formatting; collection and diagnostic verdicts stay in the command.

use unicode_width::UnicodeWidthStr;

use super::super::show::terminal_text;
use super::*;

pub(super) fn render(
    i18n: &ai_memory_core::i18n::Localizer,
    report: &DoctorReport,
    terminal: &mut crate::terminal::Terminal,
) {
    terminal.header(&i18n.text("cli-presentation-doctor-capture-coverage"));
    terminal.section(&i18n.text("cli-presentation-connection"));
    terminal.line(format_args!(
        "{}",
        crate::localization::format(
            i18n,
            "cli-presentation-capture-coverage-for-server",
            &[
                ("value0", report.workspace.to_string()),
                ("value1", report.project.to_string()),
                ("value2", report.server.to_string())
            ]
        )
    ));
    if let Some(identity) = &report.identity {
        terminal.line(format_args!(
            "{}",
            i18n.format(
                "cli-presentation-identity-server",
                &[
                    (
                        "value0",
                        terminal_text(identity.operator.as_deref().unwrap_or("anonymous"))
                    ),
                    ("value1", terminal_text(&identity.level)),
                    ("value2", terminal_text(&identity.version))
                ]
            )
        ));
    } else {
        terminal.line(format_args!(
            "{}",
            i18n.text("cli-presentation-identity-unavailable")
        ));
    }
    if let Some(posture) = report.auth_posture {
        terminal.line(format_args!(
            "{}",
            i18n.format(
                "cli-presentation-auth",
                &[("value0", posture.localized_line(i18n).to_string())]
            )
        ));
    }
    if report.capture_owner_active {
        terminal.line(format_args!(
            "{}", i18n.text("cli-presentation-ai-memory-capture-owner-is-active-native-capture-is-suppressed-in-this-proce")));
    }
    if let Some(coordinate) = &report.project_coordinate {
        terminal.text(&render_project_coordinate(i18n, coordinate));
    }
    if let Some(problem) = &report.capture_coverage_problem {
        terminal.line(format_args!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-presentation-capture-coverage-unavailable",
                &[("value0", problem.reason.to_string())]
            )
        ));
    }
    terminal.section(&i18n.text("cli-presentation-capture-health"));
    terminal.text(&render_capture_health(i18n, report));
    terminal.text(&render_plugins(i18n, &report.plugins));
    terminal.text(&render_muse(i18n, report.muse.as_ref()));
    terminal.text(&hermes::render(&report.hermes));
    terminal.text(&super::super::agentmemory_residue::render(
        &report.agentmemory_residue,
    ));
    if report.since_days == 0 {
        terminal.line(format_args!(
            "{}",
            i18n.text("cli-presentation-recent-window-all-on-disk-sessions")
        ));
    } else {
        terminal.line(format_args!(
            "{}",
            i18n.format(
                "cli-presentation-recent-window-last-days",
                &[("value0", format!("{}", report.since_days))]
            )
        ));
    }

    if let Some(problem) = &report.windows_logon {
        terminal.line(format_args!("{}", problem.render_human()));
    }

    if let Some(shared) = &report.data_dir_shared {
        terminal.line(format_args!(
            "{}",
            i18n.format(
                "cli-doctor-shared-data-dir",
                &[
                    ("path", terminal_text(&shared.path)),
                    ("mode", shared.mode.clone())
                ]
            )
        ));
    }

    if let Some(problem) = &report.marker_capture_problem {
        terminal.line(format_args!(
            "{}", crate::localization::format(i18n, "cli-presentation-the-settings-marker-has-an-invalid-capture-section-it-fails-closed-file-and", &[("value0", problem.classification.to_string())])));
    }

    if !report.native_memory.is_empty() {
        terminal.line(format_args!(
            "{}", i18n.text("cli-presentation-note-a-shell-powershell-hook-install-does-not-enforce-capture-policy-v1-excl")));
    }

    // Memory is discovered at the repo root, while coverage is specific to
    // the current directory. A store can therefore have no row to attach to.
    for memory in &report.native_memory {
        if !report.rows.iter().any(|row| row.agent == memory.agent) {
            terminal.line(format_args!("  {}", terminal_text(&memory.agent)));
            render_native_memory(i18n, memory, terminal);
        }
    }

    if report.rows.is_empty() {
        if report.capture_coverage_problem.is_some() {
            terminal.line(format_args!(
                "{}", i18n.text("cli-presentation-no-local-harness-sessions-found-for-this-project-server-capture-counts-are-u")));
        } else {
            terminal.line(format_args!(
                "{}", i18n.text("cli-presentation-no-local-harness-sessions-found-for-this-project-and-nothing-captured-yet")));
        }
        return;
    }

    terminal.section(&i18n.text("cli-presentation-agent-coverage"));
    for row in &report.rows {
        let mark = match row.uncaptured {
            Some(true) => "⚠",
            Some(false) => "✓",
            None => "?",
        };
        let captured = row.captured.map_or_else(
            || i18n.text("cli-presentation-unavailable"),
            |count| count.to_string(),
        );
        let captured_padding =
            " ".repeat(11usize.saturating_sub(UnicodeWidthStr::width(captured.as_str())));
        terminal.line(format_args!(
            "{}",
            i18n.format(
                "cli-presentation-agent-row",
                &[
                    ("value0", mark.to_string()),
                    ("value1", format!("{:<14}", terminal_text(&row.agent))),
                    ("value2", format!("{:>4}", row.local_total)),
                    ("value3", format!("{}", row.local_recent)),
                    ("value4", format!("{captured_padding}{captured}"))
                ]
            )
        ));
        if row.uncaptured == Some(true) {
            if report.capture_owner_active {
                terminal.line(format_args!(
                    "{}", i18n.text("cli-presentation-no-captured-session-check-the-external-producer-and-repository-policy")));
            } else {
                terminal.line(format_args!(
                    "{}", i18n.format("cli-presentation-ran-here-but-nothing-was-captured-install-its-hook-ai-memory-install-hooks-a", &[("value0", row.agent.to_string())])));
                // An SDK/ACP host (OpenBot, ACP) that launches Claude Code with
                // `--setting-sources` excluding `user` loads neither the
                // user-level hooks nor the plugin, so `--apply` into the user
                // settings never fires. Point those hosts at a project-scope
                // install in the launch folder (#2670).
                if row.agent == ai_memory_core::AgentKind::ClaudeCode.as_str() {
                    terminal.line(format_args!(
                        "{}", i18n.text("cli-presentation-claude-code-uncaptured-may-be-an-sdk-or-acp-host-without-user-setting-sources")));
                }
            }
        }
        if let Some(count) = row.mixed_capture_sessions.filter(|count| *count > 0) {
            terminal.line(format_args!(
                "{}", i18n.format("cli-presentation-count-session-s-contain-events-from-multiple-capture-sources-backfill-can-al", &[("value0", format!("{}", count))])));
        }
        if let Some(memory) = report.native_memory.iter().find(|m| m.agent == row.agent) {
            render_native_memory(i18n, memory, terminal);
        }
    }

    if report.capture_coverage_problem.is_some() {
        terminal.line(format_args!(
            "{}", i18n.text("cli-presentation-capture-verdict-unavailable-server-capture-counts-could-not-be-resolved")));
    } else if report.uncaptured.is_empty() {
        terminal.line(format_args!(
            "{}", i18n.text("cli-presentation-every-harness-that-ran-in-this-project-recently-is-captured-on-the-server")));
    } else {
        let remedy = if report.capture_owner_active {
            "Check the external producer and repository policy, then re-run `ai-memory doctor`."
        } else {
            "Install the hook(s) above, then re-run `ai-memory doctor` to confirm."
        };
        terminal.line(format_args!(
            "{}",
            i18n.format(
                "cli-presentation-harness-es-ran-here-recently-with-no-captured-sessions-remedy",
                &[
                    ("value0", format!("{}", report.uncaptured.len())),
                    ("value1", report.uncaptured.join(", ").to_string()),
                    ("value2", remedy.to_string())
                ]
            )
        ));
    }
}

fn render_native_memory(
    i18n: &ai_memory_core::i18n::Localizer,
    memory: &NativeMemoryReport,
    terminal: &mut crate::terminal::Terminal,
) {
    terminal.line(format_args!(
        "{}",
        i18n.message(
            "cli-presentation-native-memory-file",
            &[
                ("value0", terminal_text(&memory.path).into()),
                ("value1", memory.file_count.to_string().into()),
                ("value2", memory.file_count.into())
            ]
        )
    ));
    terminal.line(format_args!(
        "{}",
        i18n.format(
            "cli-presentation-capture",
            &[("value0", terminal_text(&memory.status))]
        )
    ));
}
