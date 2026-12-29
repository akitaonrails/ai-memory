//! `ai-memory repair-backfill-timestamps` — thin HTTP client that corrects
//! `sessions.started_at`/`ended_at` for sessions an older `backfill` already
//! imported before it carried the transcript's own event time, flattening
//! every imported session onto the import day.
//!
//! Like every other lifecycle command, this is a thin client: the server
//! (`POST /admin/repair-session-times`) owns validation (including the guard
//! that only a genuinely flattened session is ever rewritten) and the write,
//! one transaction per request through the single `WriterHandle`. This
//! command's only job is the part that must run on the operator's machine —
//! reading the local harness transcripts, which the server never has access
//! to — and it reuses `backfill`'s own discovery (`collect_local_sessions`)
//! and the `ai-memory-workstream` paged transcript reader
//! rather than re-parsing transcript formats.
//!
//! Dry-run by default: the server validates and reports without writing.
//! `--confirm` applies. See `docs/lifecycle-ops.md` for the full validation
//! list.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use ai_memory_core::SessionId;
use ai_memory_workstream::{ManagedHarness, export_transcript_delta_page, export_transcript_page};

use super::backfill::{
    MAX_BACKFILL_PAGES_PER_SESSION, SessionRef, collect_local_sessions, import_session_dir,
    next_transcript_cursor,
};
use super::run;
use super::show::terminal_text;
use crate::cli::RepairBackfillTimestampsArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, post_json};

/// One request never carries more candidates than the server's
/// `MAX_REPAIR_SESSIONS` (`ai-memory-mcp/src/admin.rs`) accepts; a larger
/// local batch is split into several requests, each its own transaction.
const MAX_SESSIONS_PER_REQUEST: usize = 2_000;

/// One candidate posted to `POST /admin/repair-session-times`.
#[derive(Debug, Clone, Serialize)]
struct SessionTimesItem {
    session_id: String,
    started_at_us: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended_at_us: Option<i64>,
}

#[derive(Debug, Serialize)]
struct RepairSessionTimesRequest {
    workspace: String,
    project: String,
    sessions: Vec<SessionTimesItem>,
    confirm: bool,
}

/// The server's response, kept in full (not just a summarized subset) so
/// `--json` can pass it straight through and the human report can print
/// concrete old/new values.
#[derive(Debug, Deserialize, Serialize)]
struct RepairSessionTimesResponse {
    dry_run: bool,
    repaired: Vec<RepairedItem>,
    skipped: Vec<SkippedItem>,
}

#[derive(Debug, Deserialize, Serialize)]
struct RepairedItem {
    session_id: String,
    old_started_at_us: i64,
    #[serde(default)]
    old_ended_at_us: Option<i64>,
    new_started_at_us: i64,
    #[serde(default)]
    new_ended_at_us: Option<i64>,
    #[serde(default)]
    end_kept_open: bool,
}

#[derive(Debug, Deserialize, Serialize)]
struct SkippedItem {
    session_id: String,
    reason: String,
}

/// First/last event timestamp of one local session's transcript, in Unix
/// microseconds. `None` when the transcript could not be read or carried no
/// parseable `occurred_at` on any event.
async fn session_time_span(
    home: &Path,
    cwd: &Path,
    session_dir: Option<&Path>,
    session: &SessionRef,
) -> Option<(i64, i64)> {
    let mut page = export_transcript_page(
        session.harness,
        home,
        cwd,
        session_dir,
        &session.native_session_id,
        None,
    )
    .await
    .ok()?;
    let mut first_us: Option<i64> = None;
    let mut last_us: Option<i64> = None;
    let mut seen = std::collections::HashSet::new();
    loop {
        for event in &page.transcript.events {
            let Some(us) = event
                .occurred_at
                .as_deref()
                .and_then(|s| s.parse::<jiff::Timestamp>().ok())
                .map(jiff::Timestamp::as_microsecond)
            else {
                continue;
            };
            first_us = Some(first_us.map_or(us, |f| f.min(us)));
            last_us = Some(last_us.map_or(us, |l| l.max(us)));
        }
        if !page.has_more {
            break;
        }
        // Unlike a partial backfill, a partial timestamp span could make a
        // healthy session look flattened. Only offer complete transcripts.
        let cursor = next_transcript_cursor(page.transcript.source_cursor, &mut seen).ok()?;
        if seen.len() >= MAX_BACKFILL_PAGES_PER_SESSION {
            return None;
        }
        page = export_transcript_delta_page(
            session.harness,
            home,
            cwd,
            session_dir,
            &session.native_session_id,
            &cursor,
        )
        .await
        .ok()?;
    }
    Some((first_us?, last_us?))
}

fn format_us(us: i64) -> String {
    jiff::Timestamp::from_microsecond(us)
        .map(|t| t.to_string())
        .unwrap_or_else(|_| us.to_string())
}

/// Build one candidate per local session with a readable transcript
/// timestamp. `session_dir` is resolved once per harness (it only depends on
/// the harness, not the session), not once per session, and from the store
/// `backfill` imported the session from, with `env` the environment
/// `Config::load` captured.
async fn build_candidates(
    home: &Path,
    cwd: &Path,
    sessions: &[SessionRef],
    env: &dyn Fn(&str) -> Option<OsString>,
) -> (Vec<SessionTimesItem>, usize) {
    build_candidates_with(home, cwd, sessions, |harness| {
        import_session_dir(home, cwd, harness, env)
    })
    .await
}

/// [`build_candidates`] with the relocation lookup passed in, for the same
/// reason as `backfill::collect_local_sessions_with`: tests pass `|_| None` so
/// a developer's `CLAUDE_CONFIG_DIR` cannot hide a fixture planted under a
/// temporary `$HOME`.
async fn build_candidates_with(
    home: &Path,
    cwd: &Path,
    sessions: &[SessionRef],
    session_dir_for: impl Fn(ManagedHarness) -> Option<std::path::PathBuf>,
) -> (Vec<SessionTimesItem>, usize) {
    // A small, fixed set of harnesses: a linear scan avoids requiring `Hash`
    // on `ManagedHarness` for a handful of entries.
    let mut session_dirs: Vec<(ManagedHarness, Option<std::path::PathBuf>)> = Vec::new();
    let mut items = Vec::with_capacity(sessions.len());
    let mut uncaptured = 0usize;
    for session in sessions {
        let session_dir = match session_dirs.iter().find(|(h, _)| *h == session.harness) {
            Some((_, dir)) => dir.clone(),
            None => {
                let dir = session_dir_for(session.harness);
                session_dirs.push((session.harness, dir.clone()));
                dir
            }
        };
        let Some((first_us, last_us)) =
            session_time_span(home, cwd, session_dir.as_deref(), session).await
        else {
            uncaptured += 1;
            continue;
        };
        let session_id = SessionId::from_native(&session.native_session_id);
        items.push(SessionTimesItem {
            session_id: session_id.to_string(),
            started_at_us: first_us,
            ended_at_us: Some(last_us),
        });
    }
    (items, uncaptured)
}

/// Run the `repair-backfill-timestamps` subcommand.
///
/// # Errors
/// Returns an error when the scope cannot be resolved, the local harness
/// session stores cannot be located, or the server is unreachable or answers
/// non-2xx.
pub async fn run(config: &Config, args: RepairBackfillTimestampsArgs) -> Result<()> {
    let i18n = &config.i18n;
    let (workspace, project) =
        super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
    let cwd = std::env::current_dir()
        .context(i18n.text("cli-doctor-resolving-the-current-working-directory"))?;
    let home = run::native_home(config)
        .context(i18n.text("cli-backfill-locating-the-local-harness-session-stores"))?;

    // Same discovery `backfill` uses to select what it would import: every
    // local native session (across every scanned harness) whose recorded cwd
    // matches this checkout. Sharing it means this command looks at exactly
    // the sessions `backfill` itself would have found.
    let env = |name: &str| config.runtime_env.var_os(name);
    let (sessions, limit_hit) = collect_local_sessions(&home, &cwd, None, &env).await;
    let (items, uncaptured) = build_candidates(&home, &cwd, &sessions, &env).await;

    if items.is_empty() {
        if args.json {
            println!("[]");
            return Ok(());
        }
        println!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-repair-backfill-timestamps-ai-memory-repair-backfill-timestamps-for-workspace-project-no-local-transcri",
                &[
                    ("value0", workspace.to_string()),
                    ("value1", project.to_string()),
                    ("value2", format!("{}", uncaptured))
                ]
            )
        );
        print_scan_limit_note(i18n, &limit_hit);
        return Ok(());
    }

    let endpoint = ServerEndpoint::for_checkout(config).await?;
    let mut responses = Vec::new();
    for chunk in items.chunks(MAX_SESSIONS_PER_REQUEST) {
        let response: RepairSessionTimesResponse = post_json(
            &endpoint,
            "/admin/repair-session-times",
            &RepairSessionTimesRequest {
                workspace: workspace.clone(),
                project: project.clone(),
                sessions: chunk.to_vec(),
                confirm: args.confirm,
            },
        )
        .await?;
        responses.push(response);
    }

    if args.json {
        println!("{}", serde_json::to_string_pretty(&responses)?);
        return Ok(());
    }

    let dry_run = responses.first().is_none_or(|r| r.dry_run);
    let total_repaired: usize = responses.iter().map(|r| r.repaired.len()).sum();
    let total_skipped: usize = responses.iter().map(|r| r.skipped.len()).sum();
    let mut skipped_by_reason: BTreeMap<&str, usize> = BTreeMap::new();
    for response in &responses {
        for skip in &response.skipped {
            *skipped_by_reason.entry(skip.reason.as_str()).or_default() += 1;
        }
    }

    println!(
        "{}",
        crate::localization::format(
            i18n,
            "cli-repair-backfill-timestamps-ai-memory-repair-backfill-timestamps-for-workspace-project-total-repaired-se",
            &[
                ("value0", workspace.to_string()),
                ("value1", project.to_string()),
                ("value2", format!("{}", total_repaired)),
                (
                    "value3",
                    (if dry_run {
                        "would be repaired"
                    } else {
                        "repaired"
                    })
                    .to_string()
                ),
                ("value4", format!("{}", total_skipped)),
                ("value5", format!("{}", uncaptured))
            ]
        )
    );
    if responses.len() > 1 {
        println!(
            "{}", i18n.format("cli-repair-backfill-timestamps-sent-session-s-across-request-s-of-up-to-max-sessions-per-request-each-one-t", &[("value0", format!("{}", items.len())), ("value1", format!("{}", responses.len())), ("value2", format!("{}", MAX_SESSIONS_PER_REQUEST))]));
    }
    for (reason, count) in &skipped_by_reason {
        println!(
            "{}",
            i18n.format(
                "cli-repair-backfill-timestamps-skipped-reason-count",
                &[
                    ("value0", terminal_text(reason)),
                    ("value1", format!("{}", count))
                ]
            )
        );
    }
    print_scan_limit_note(i18n, &limit_hit);

    for response in &responses {
        for repaired in &response.repaired {
            println!(
                "  {}: {} .. {} -> {} .. {}{}",
                terminal_text(&repaired.session_id),
                format_us(repaired.old_started_at_us),
                repaired
                    .old_ended_at_us
                    .map_or_else(|| "open".to_string(), format_us),
                format_us(repaired.new_started_at_us),
                repaired
                    .new_ended_at_us
                    .map_or_else(|| "open".to_string(), format_us),
                if repaired.end_kept_open {
                    " (end left open)"
                } else {
                    ""
                },
            );
        }
    }
    if dry_run && total_repaired > 0 {
        println!(
            "{}", i18n.text("cli-repair-backfill-timestamps-dry-run-nothing-was-written-re-run-with-confirm-to-apply-recorded-in-audit-l"));
    }
    Ok(())
}

/// A harness whose local scan came back at the cap means older sessions may
/// exist that were not even considered — surface that instead of silently
/// under-reporting.
fn print_scan_limit_note(i18n: &ai_memory_core::i18n::Localizer, limit_hit: &[ManagedHarness]) {
    for harness in limit_hit {
        println!(
            "{}", i18n.format("cli-repair-backfill-timestamps-note-returned-the-maximum-scanned-sessions-for-this-checkout-older-sessions", &[("value0", harness.as_str().to_string())]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--json` aside, the human report reads real server-supplied old/new
    /// values, not values this command invented — this is a compile-time
    /// shape check on the (de)serialization, not an HTTP test (the HTTP path
    /// is covered by `admin_repair_session_times.rs` on the server side).
    #[test]
    fn repair_session_times_response_round_trips_through_json() {
        let response = RepairSessionTimesResponse {
            dry_run: true,
            repaired: vec![RepairedItem {
                session_id: "11111111-2222-3333-4444-555555555555".into(),
                old_started_at_us: 2,
                old_ended_at_us: Some(3),
                new_started_at_us: 0,
                new_ended_at_us: Some(1),
                end_kept_open: false,
            }],
            skipped: vec![SkippedItem {
                session_id: "22222222-3333-4444-5555-666666666666".into(),
                reason: "not_flattened".into(),
            }],
        };
        let json = serde_json::to_string(&response).unwrap();
        let back: RepairSessionTimesResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back.repaired[0].new_started_at_us, 0);
        assert_eq!(back.skipped[0].reason, "not_flattened");
    }

    #[tokio::test]
    async fn repair_uses_all_transcript_pages_or_skips_the_session() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let dir = home
            .path()
            .join(".claude/projects")
            .join(ai_memory_workstream::claude_project_dir_name(cwd.path()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let path = dir.join(format!("{id}.jsonl"));
        let session = SessionRef {
            harness: ManagedHarness::Claude,
            native_session_id: id.to_owned(),
            updated_at: std::time::UNIX_EPOCH,
        };
        let record = |blocks, timestamp| {
            serde_json::json!({
                "sessionId": id, "cwd": cwd.path(), "type": "user", "timestamp": timestamp,
                "message": {"role": "user", "content": vec!["text"; blocks]},
            })
        };
        let first = record(4_096, "2020-01-01T00:05:00Z");
        // The earliest event may be on the second page.
        let last = record(1, "2020-01-01T00:00:00Z");
        std::fs::write(&path, format!("{first}\n{last}\n")).unwrap();
        let span = session_time_span(home.path(), cwd.path(), None, &session).await;
        assert_eq!(span, Some((1_577_836_800_000_000, 1_577_837_100_000_000)));

        // A single record cannot be split across pages. Never repair from
        // just the first page if the next record cannot fit on its own.
        let oversized = record(4_097, "2020-01-01T00:10:00Z");
        std::fs::write(&path, format!("{first}\n{oversized}\n")).unwrap();
        assert_eq!(
            session_time_span(home.path(), cwd.path(), None, &session).await,
            None
        );
    }

    /// The repair reads a Qwen Code session from the store `backfill`
    /// imported it from, wherever the user settings or the captured
    /// `QWEN_HOME` moved that store. Resolving it without the launch roots
    /// looked under the default `~/.qwen` and reported the session as never
    /// captured.
    #[tokio::test]
    async fn build_candidates_reads_a_relocated_qwen_store() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let cwd = root.join("repo");
        std::fs::create_dir_all(&cwd).unwrap();
        let session_id = "129fb520-b2ec-4e15-abf0-5f066da4c94b";
        let plant = |store: &Path| {
            let chats = store.join("projects").join("fixture").join("chats");
            std::fs::create_dir_all(&chats).unwrap();
            let record = serde_json::json!({
                "uuid": "u1",
                "parentUuid": null,
                "sessionId": session_id,
                "timestamp": "2026-12-08T00:21:56.803Z",
                "cwd": cwd,
                "type": "user",
                "message": {"role": "user", "parts": [{"text": "hello"}]},
            });
            std::fs::write(
                chats.join(format!("{session_id}.jsonl")),
                format!("{record}\n"),
            )
            .unwrap();
        };
        // No machine-wide Qwen settings may leak into the fixture.
        let missing = root.join("no-system-settings.json").into_os_string();
        let settings_env = vec![
            ("QWEN_CODE_SYSTEM_SETTINGS_PATH", missing.clone()),
            ("QWEN_CODE_SYSTEM_DEFAULTS_PATH", missing),
        ];
        let mut qwen_home_env = settings_env.clone();
        qwen_home_env.push(("QWEN_HOME", "~/relocated-qwen".into()));
        let settings_store = home.join("qwen-runtime");
        std::fs::create_dir_all(home.join(".qwen")).unwrap();
        std::fs::write(
            home.join(".qwen/settings.json"),
            "{\"advanced\": {\"runtimeOutputDir\": \"~/qwen-runtime\"}}\n",
        )
        .unwrap();
        let qwen_home_store = home.join("relocated-qwen");

        for (vars, store) in [
            (&settings_env, &settings_store),
            (&qwen_home_env, &qwen_home_store),
        ] {
            if store == &qwen_home_store {
                std::fs::remove_dir_all(&settings_store).unwrap();
            }
            plant(store);
            let env = |name: &str| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.clone())
            };
            let (sessions, _) = collect_local_sessions(&home, &cwd, None, &env).await;
            assert!(
                sessions
                    .iter()
                    .any(|session| session.harness == ManagedHarness::Qwen),
                "backfill must list the session in {}: {sessions:?}",
                store.display()
            );
            let (items, uncaptured) = build_candidates(&home, &cwd, &sessions, &env).await;
            assert_eq!(uncaptured, 0, "{} was not read: {items:?}", store.display());
            let item = items
                .iter()
                .find(|item| item.session_id == session_id)
                .unwrap_or_else(|| panic!("no candidate for {session_id} in {items:?}"));
            assert_eq!(
                item.started_at_us,
                "2026-12-08T00:21:56.803Z"
                    .parse::<jiff::Timestamp>()
                    .unwrap()
                    .as_microsecond()
            );
        }
    }

    /// End-to-end proof that this command's own candidate-building reads a
    /// planted transcript's real event timestamps (not the file's mtime or
    /// any other stand-in), mirroring
    /// `backfill::tests::collect_local_sessions_finds_a_planted_claude_session_for_this_cwd`.
    /// Unix-gated for the same reason that test is: the fixture uses a
    /// POSIX-encoded `~/.claude/projects/<enc-cwd>/` layout.
    #[cfg(unix)]
    #[tokio::test]
    async fn build_candidates_reads_the_planted_transcripts_own_timestamps() {
        let home = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let session_dir = home
            .path()
            .join(".claude")
            .join("projects")
            .join(cwd.path().to_string_lossy().replace('/', "-"));
        std::fs::create_dir_all(&session_dir).unwrap();
        let native_id = "11111111-2222-3333-4444-555555555555";
        let header =
            serde_json::json!({"sessionId": native_id, "cwd": cwd.path().to_string_lossy()});
        let first = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": "hello"},
            "timestamp": "2020-01-01T00:00:00Z",
        });
        let last = serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "content": "hi back"},
            "timestamp": "2020-01-01T00:05:00Z",
        });
        std::fs::write(
            session_dir.join("sess.jsonl"),
            format!("{header}\n{first}\n{last}\n"),
        )
        .unwrap();

        let (sessions, limit_hit) = crate::commands::backfill::collect_local_sessions_with(
            home.path(),
            cwd.path(),
            None,
            |_| None,
        )
        .await;
        assert!(limit_hit.is_empty(), "{limit_hit:?}");
        let (items, uncaptured) =
            build_candidates_with(home.path(), cwd.path(), &sessions, |_| None).await;
        assert_eq!(uncaptured, 0, "{items:?}");
        let claude_item = items
            .iter()
            .find(|item| item.session_id == native_id)
            .unwrap_or_else(|| panic!("no candidate for {native_id} in {items:?}"));
        assert_eq!(
            claude_item.started_at_us,
            "2020-01-01T00:00:00Z"
                .parse::<jiff::Timestamp>()
                .unwrap()
                .as_microsecond()
        );
        assert_eq!(
            claude_item.ended_at_us,
            Some(
                "2020-01-01T00:05:00Z"
                    .parse::<jiff::Timestamp>()
                    .unwrap()
                    .as_microsecond()
            )
        );
    }
}
