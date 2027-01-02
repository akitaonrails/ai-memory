//! Exercise terminal output through the shipped CLI and loopback HTTP fixtures.

use std::path::Path;
use std::process::Output;
use std::time::Duration;

use axum::http::StatusCode;
use axum::routing::{any, patch};
use axum::{Json, Router};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_ai-memory");
const TEXT: &str = "café\u{1b}[31mforged\r";
const SAFE: &str = "café?[31mforged?";
const ID: &str = "11111111-2222-4333-8444-555555555555";

/// Whether `text` holds `word` on its own. Chinese puts no spaces around names,
/// so words end at any character that is not an ASCII letter, digit or hyphen.
fn names_word(text: &str, word: &str) -> bool {
    text.split(|character: char| !character.is_ascii_alphanumeric() && character != '-')
        .any(|candidate| candidate == word)
}

#[test]
fn assistant_capture_help_and_rejection_include_antigravity_and_pi() {
    let temp = tempfile::tempdir().unwrap();
    for language in ["en", "pt-BR", "es-AR", "zh-CN", "tr"] {
        let installer = || {
            let mut command = super::e2e_support::hermetic(BIN);
            command
                .current_dir(temp.path())
                .arg("--data-dir")
                .arg(temp.path())
                .args(["--language", language, "install-hooks"]);
            command
        };
        let help = installer().arg("--help").output().unwrap();
        assert!(help.status.success(), "{help:?}");
        let stdout = String::from_utf8_lossy(&help.stdout);
        let section = stdout
            .lines()
            .skip_while(|line| line.trim() != "--capture-assistant")
            .skip(1)
            .take_while(|line| !line.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            section.contains("Antigravity CLI") && names_word(&section, "Pi"),
            "{language}: --capture-assistant help missing Antigravity CLI or Pi: {section}"
        );

        let failed = installer()
            .env("AI_MEMORY_HOOK_PLATFORM", "posix")
            .args(["--agent", "antigravity", "--capture-assistant"])
            .output()
            .unwrap();
        assert!(!failed.status.success(), "{failed:?}");
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert!(
            stderr.contains("antigravity-cli")
                && stderr
                    .lines()
                    .filter(
                        |line| line.contains("--capture-assistant") && line.contains("opencode2")
                    )
                    .any(|line| names_word(line, "pi")),
            "{language}: rejection missing antigravity-cli or pi: {stderr}"
        );
    }
}

struct Fixture {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start(routes: impl FnOnce(&str) -> Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = routes(&url);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, task }
    }

    async fn json(path: &str, body: Value) -> Self {
        Self::start(|_| Router::new().route(path, any(move || async { Json(body) }))).await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn command(root: &Path, url: &str, args: &[&str]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(BIN);
    cmd.env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("HOME", root)
        .env("USERPROFILE", root)
        .env("AI_MEMORY_HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("share"))
        .env("AI_MEMORY_DATA_DIR", root.join("data"))
        .env("AI_MEMORY_SERVER_URL", url)
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .current_dir(root)
        .args(args)
        .kill_on_drop(true);
    cmd
}

async fn cli(root: &Path, url: &str, args: &[&str]) -> Output {
    let mut cmd = command(root, url, args);
    tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .expect("CLI exceeded the fixture deadline")
        .unwrap()
}

fn assert_human(output: &Output, success: bool, replacements: usize) {
    assert_eq!(output.status.success(), success, "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    for text in [&stdout, &stderr] {
        assert!(
            !text.contains(['\u{1b}', '\r']),
            "server control characters reached the terminal: {text:?}"
        );
    }
    assert!(
        stdout.matches(SAFE).count() + stderr.matches(SAFE).count() >= replacements,
        "the server fields must remain visible after rendering: {output:?}"
    );
}

#[rstest::rstest]
#[case::api_key_list(
    &["api-key", "list"], "/admin/api-credentials",
    json!({"credentials": [{"id": TEXT, "user_id": "user", "label": TEXT,
        "preview": TEXT, "created_at": 0}]}), 3)]
#[case::api_key_add(
    &["api-key", "add", "--username", "user", "--label", "label"],
    "/admin/api-credentials", json!({"credential": {"id": TEXT, "user_id": "user",
        "label": TEXT, "created_at": 0}, "token": TEXT}), 3)]
#[case::api_key_rename(
    &["api-key", "rename", "key", "--label", "label"], "/admin/api-credentials/key",
    json!({"credential": {"id": TEXT, "user_id": "user", "label": TEXT,
        "created_at": 0}}), 2)]
#[case::api_key_rotate(
    &["api-key", "rotate", "key", "--yes"], "/admin/api-credentials/key/rotate",
    json!({"credential": {"id": TEXT, "user_id": "user", "label": TEXT,
        "created_at": 0}, "token": TEXT}), 3)]
#[case::user_grants(
    &["user", "grants"], "/admin/projects/grants",
    json!({"grants": [{"username": TEXT, "workspace": TEXT, "project": TEXT,
        "level": TEXT}]}), 4)]
#[case::project_grants(
    &["project", "grants", "--workspace", "ws", "--project", "proj"],
    "/admin/projects/grants", json!({"grants": [{"username": TEXT,
        "workspace": TEXT, "project": TEXT, "level": TEXT}]}), 4)]
#[case::user_list(
    &["user", "list"], "/admin/users", json!({"users": [{"id": "user",
        "username": TEXT, "name": TEXT, "role": TEXT, "created_at": 0}]}), 3)]
#[case::user_add(
    &["user", "add-human", "--username", "user"], "/admin/human-users",
    json!({"user": {"id": "user", "username": TEXT, "name": TEXT, "email": TEXT,
        "role": TEXT, "created_at": 0}, "temporary_password": TEXT}), 5)]
#[case::user_reset_password(
    &["user", "reset-password", "user", "--yes"], "/admin/users/user/reset-password",
    json!({"user": {"id": "user", "username": TEXT, "name": TEXT, "email": TEXT,
        "role": TEXT, "created_at": 0}, "temporary_password": TEXT}), 5)]
#[case::user_patch(
    &["user", "patch", "user", "--name", "name"], "/admin/users/user",
    json!({"user": {"id": "user", "username": TEXT, "created_at": 0}}), 1)]
#[case::project_access(
    &["project", "access", "--project", "proj", "--mode", "restricted"],
    "/admin/projects/access", json!({"mode": TEXT, "previous": TEXT,
        "changed": true, "without_access": [TEXT]}), 3)]
#[case::checkpoints(
    &["checkpoints"], "/admin/checkpoints",
    json!([{"oid": "oid", "short_oid": TEXT, "time": 0, "summary": TEXT}]), 2)]
#[case::commit_created(
    &["commit", "--message", "message"], "/admin/commit",
    json!({"committed": true, "oid": TEXT}), 1)]
#[case::commit_unchanged(
    &["commit", "--message", "message"], "/admin/commit",
    json!({"committed": false, "reason": TEXT}), 1)]
#[case::delete_page(
    &["delete-page", "--workspace", "ws", "--project", "proj", "--path", "notes/a.md"],
    "/admin/delete-page", json!({"path": TEXT, "deleted": true}), 1)]
#[case::delete_page_dry_run(
    &["delete-page", "--dry-run", "--workspace", TEXT, "--project", TEXT, "--path", "notes/café\u{1b}[31mforged\r.md"],
    "/admin/delete-page", json!({}), 3)]
#[case::write_page(
    &["write-page", "--workspace", "ws", "--project", "proj", "--path", "notes/a.md", "--body", "body"],
    "/admin/write-page", json!({"page_id": "page", "path": TEXT, "manifest_warning": TEXT}), 2)]
#[case::restore_page(
    &["restore-page", "--workspace", "ws", "--project", "proj", "--path", "notes/a.md", "--from", "HEAD"],
    "/admin/restore-page", json!({"page_id": "page", "path": TEXT,
        "restored_from": TEXT, "pre_checkpoint": TEXT, "checkpoint": TEXT}), 4)]
#[case::handoffs(
    &["handoffs", "--workspace", "ws", "--project", "proj"], "/admin/handoffs",
    json!({"handoffs": [{"id": TEXT, "from_agent": TEXT, "to_agent": TEXT,
        "cwd": TEXT, "created_at_ms": 0}]}), 4)]
#[case::search_scoped(
    &["search", "query", "--workspace", "ws", "--project", "proj"], "/admin/search",
    json!([{"path": TEXT, "title": TEXT, "snippet": TEXT, "rank": -1.0}]), 3)]
#[case::search_global(
    &["search", "query", "--global"], "/admin/search",
    json!([{"workspace": TEXT, "project": TEXT, "path": TEXT, "title": TEXT,
        "snippet": TEXT, "rank": -1.0}]), 5)]
#[case::recent(
    &["recent", "--global"], "/admin/recent",
    json!([{"workspace": TEXT, "project": TEXT, "path": TEXT, "title": TEXT,
        "snippet": TEXT, "updated_at": TEXT}]), 6)]
#[case::list_projects(
    &["list-projects"], "/api/v1/projects", json!([{"workspace_name": TEXT,
        "project_name": TEXT, "project_id": TEXT, "page_count": 1, "last_updated": TEXT}]), 4)]
#[case::llm_test_server(
    &["llm-test", "--server"], "/admin/llm-test",
    json!({"provider": TEXT, "model": TEXT, "latency_ms": 1}), 2)]
#[case::purge_project(
    &["purge-project", "--workspace", "ws", "--project", "proj", "--confirm"],
    "/admin/purge-project", json!({"label": TEXT}), 1)]
#[case::purge_project_orphaned_workstreams(
    &["purge-project", "--workspace", "ws", "--project", "proj", "--confirm"],
    "/admin/purge-project", json!({"label": "ws/proj", "workstream_ids": [TEXT]}), 1)]
#[case::purge_session_files(
    &["purge-session", "--workspace", "ws", "--project", "proj", "--session-id", ID, "--confirm"],
    "/admin/purge-session", json!({"files_deleted": [TEXT], "files_failed": [TEXT]}), 2)]
#[case::rename_workstream_changed(
    &["rename-workstream", "--workspace", "ws", "--project", "proj", "--from", "old", "--to", "new"],
    "/workstream/rename", json!({"workstream_id": ID, "from": TEXT, "to": format!("new-{TEXT}")}), 2)]
#[case::rename_workstream_unchanged(
    &["rename-workstream", "--workspace", "ws", "--project", "proj", "--from", "old", "--to", "new"],
    "/workstream/rename", json!({"workstream_id": ID, "from": TEXT, "to": TEXT}), 1)]
#[case::workstreams(
    &["workstreams", "--workspace", "ws", "--project", "proj"], "/workstream/recent",
    json!([{"workstream_id": ID, "name": TEXT, "created_at": "2026-01-01T00:00:00Z",
        "last_active_at": "2026-01-01T00:00:00Z", "current": true}]), 1)]
#[case::pending_list(
    &["pending-writes", "list", "--workspace", "ws", "--project", "proj"],
    "/admin/pending-writes", json!([{"id": TEXT, "status": TEXT, "operation": TEXT,
        "target_path": TEXT, "kind": "rule", "title": "title", "confidence": 0.9}]), 4)]
#[case::reorg(
    &["reorg", "--dry-run"], "/admin/reorg", json!({"dry_run": true,
        "plan": [{"session_id": TEXT, "cwd": TEXT, "new_project": TEXT}],
        "summary": {"sessions_moved": 1, "observations_updated": 1,
            "pages_graveyarded": 0, "distinct_new_projects": 1}}), 3)]
#[case::audit_contamination(
    &["audit-contamination"], "/admin/audit-contamination", json!({"findings": [{
        "check": TEXT, "confidence": TEXT, "entity_kind": "session", "entity_id": TEXT,
        "landed_workspace": TEXT, "landed_project": TEXT}]}), 5)]
#[case::profile_list(
    &["profile", "list"], "/admin/profile/list", json!({
        "scope": {"workspace": TEXT, "project": TEXT}, "entries": [{"path": TEXT,
            "statement": TEXT, "applies_to": [TEXT], "enforced_by": false}]}), 5)]
#[case::merge_project(
    &["merge-project", "--workspace", "ws", "--from", "old", "--into", "new"],
    "/admin/merge-project", json!({"from": TEXT, "into": TEXT, "manifest_warning": TEXT}), 3)]
#[case::rename_project(
    &["rename-project", "--workspace", "ws", "--from", "old", "--to", "new"],
    "/admin/rename-project", json!({"from": TEXT, "manifest_warning": TEXT}), 2)]
#[tokio::test]
async fn human_server_fields_are_inert(
    #[case] args: &[&str],
    #[case] path: &str,
    #[case] body: Value,
    #[case] replacements: usize,
) {
    let root = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.path().join("gitconfig"))
            .arg(root.path())
            .status()
            .unwrap()
            .success()
    );
    let fixture = Fixture::json(path, body).await;
    assert_human(
        &cli(root.path(), &fixture.url, args).await,
        true,
        replacements,
    );
}

#[tokio::test]
async fn api_key_rename_patches_only_the_trimmed_label() {
    let fixture = Fixture::start(|_| {
        Router::new().route(
            "/admin/api-credentials/key",
            patch(|Json(request): Json<Value>| async move {
                assert_eq!(request, json!({ "label": "laptop" }));
                Json(json!({"credential": {"id": "key", "user_id": "user",
                    "label": "laptop", "created_at": 0}}))
            }),
        )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let output = cli(
        root.path(),
        &fixture.url,
        &["api-key", "rename", "key", "--label", " laptop "],
    )
    .await;
    assert!(output.status.success(), "{output:?}");
}

#[tokio::test]
async fn workstreams_labels_an_explicit_project_id_instead_of_the_checkout_project() {
    let root = tempfile::tempdir().unwrap();
    git2::Repository::init(root.path()).unwrap();
    std::fs::write(
        root.path().join(".ai-memory.toml"),
        "workspace = \"team\"\nproject = \"other-project\"\n",
    )
    .unwrap();
    let fixture = Fixture::start(|_| {
        Router::new().route(
            "/workstream/recent",
            any(|Json(request): Json<Value>| async move {
                assert_eq!(request["workspace"], "team");
                assert_eq!(request["project_id"], ID);
                assert_eq!(request["project"], "");
                Json(json!([]))
            }),
        )
    })
    .await;
    let output = cli(
        root.path(),
        &fixture.url,
        &["workstreams", "--project-id", ID],
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(&format!("team/{ID}:")), "{stdout}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("other-project"));
}

#[tokio::test]
async fn workstream_search_refuses_a_page_that_ignores_before_sequence() {
    let root = tempfile::tempdir().unwrap();
    // A pre-3.7 server always sends the newest page for an empty query.
    let fixture = Fixture::json(
        &format!("/workstream/{ID}/events"),
        json!([{"sequence": 42, "event_id": "event", "agent": "codex",
            "native_session_id": "native", "kind": "message", "content": "latest"}]),
    )
    .await;
    for (cursor, valid) in [("42", false), ("41", false), ("43", true)] {
        let args = [
            "workstream-search",
            "--workstream-id",
            ID,
            "--before-sequence",
            cursor,
            "--json",
        ];
        let output = cli(root.path(), &fixture.url, &args).await;
        assert_eq!(output.status.success(), valid, "{output:?}");
        if valid {
            let events: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(events[0]["sequence"], 42);
        } else {
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains("--before-sequence"));
        }
    }
}

#[rstest::rstest]
#[case::unchanged(false, None)]
#[case::changed(true, Some(TEXT))]
#[case::created(true, None)]
#[tokio::test]
async fn grant_confirmation(#[case] changed: bool, #[case] previous: Option<&str>) {
    let fixture = Fixture::json(
        "/admin/users/user/grant",
        json!({
            "changed": changed, "previous": previous, "level": TEXT,
        }),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let output = cli(
        root.path(),
        &fixture.url,
        &[
            "user",
            "grant",
            "--user",
            "user",
            "--workspace",
            "ws",
            "--project",
            "proj",
            "--level",
            "read",
        ],
    )
    .await;
    assert_human(&output, true, 1 + usize::from(previous.is_some()));
}

#[rstest::rstest]
#[case::project_raw("purge-project", false)]
#[case::project_json_error("purge-project", true)]
#[case::session_raw("purge-session", false)]
#[case::session_json_error("purge-session", true)]
#[tokio::test]
async fn purge_preview_error(#[case] command: &str, #[case] json_error: bool) {
    let body = if json_error {
        json!({"error": TEXT}).to_string()
    } else {
        TEXT.to_owned()
    };
    let path = format!("/admin/{command}");
    let fixture = Fixture::start(|_| {
        Router::new().route(&path, any(move || async { (StatusCode::CONFLICT, body) }))
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let mut args = vec![command, "--workspace", "ws", "--project", "proj"];
    if command == "purge-session" {
        args.extend(["--session-id", ID]);
    }
    assert_human(&cli(root.path(), &fixture.url, &args).await, false, 1);
}

#[tokio::test]
async fn purge_project_preview_label() {
    let fixture = Fixture::json(
        "/admin/purge-project",
        json!({"dry_run": true, "label": TEXT}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &["purge-project", "--workspace", "ws", "--project", "proj"],
        )
        .await,
        false,
        1,
    );
}

/// A decode failure quotes the server's value back (serde names the unknown
/// variant verbatim), so the exit report must neutralize it too.
#[tokio::test]
async fn decode_error_quoting_server_text() {
    let fixture = Fixture::json(
        "/workstream/recent",
        json!([{"workstream_id": ID, "name": "name", "created_at": "2026-01-01T00:00:00Z",
            "last_active_at": "2026-01-01T00:00:00Z", "current": true,
            "linked_harnesses": [TEXT]}]),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.path().join("gitconfig"))
            .arg(root.path())
            .status()
            .unwrap()
            .success()
    );
    let output = cli(
        root.path(),
        &fixture.url,
        &["workstreams", "--workspace", "ws", "--project", "proj"],
    )
    .await;
    assert_human(&output, false, 1);
}

#[tokio::test]
async fn http_error_body() {
    let fixture = Fixture::start(|_| {
        Router::new().route(
            "/admin/api-credentials",
            any(|| async { (StatusCode::BAD_GATEWAY, TEXT) }),
        )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(root.path(), &fixture.url, &["api-key", "list"]).await,
        false,
        1,
    );
}

#[rstest::rstest]
#[case::page(&["read-page", "--workspace", "ws", "--project", "proj", "--path", "notes/a.md"],
    "/admin/read-page", json!({"path": TEXT, "title": TEXT,
        "body": format!("first line\n{TEXT}\nlast line\n"), "frontmatter": {}}), 3)]
#[case::pending_show(&["pending-writes", "show", "proposal", "--workspace", "ws", "--project", "proj"],
    "/admin/pending-writes/proposal", json!({"summary": {"id": "proposal", "status": TEXT,
        "operation": "create", "target_path": TEXT, "kind": "rule", "title": TEXT,
        "confidence": 0.9}, "rationale": TEXT, "body_markdown": format!("first line\n{TEXT}\nlast line\n"),
        "events": []}), 5)]
#[case::pending_diff(&["pending-writes", "diff", "proposal", "--workspace", "ws", "--project", "proj"],
    "/admin/pending-writes/proposal/diff", json!({"diff": format!("first line\n{TEXT}\nlast line\n")}), 1)]
#[case::workstream_search(&["workstream-search", "--workstream-id", ID],
    "/workstream/11111111-2222-4333-8444-555555555555/events", json!([{"sequence": 1,
        "event_id": "event", "agent": "codex", "native_session_id": "native", "kind": "message",
        "role": TEXT, "content": format!("first line\n{TEXT}\nlast line\n")}]), 2)]
#[tokio::test]
async fn multiline_content(
    #[case] args: &[&str],
    #[case] path: &str,
    #[case] body: Value,
    #[case] replacements: usize,
) {
    let fixture = Fixture::json(path, body).await;
    let root = tempfile::tempdir().unwrap();
    let output = cli(root.path(), &fixture.url, args).await;
    assert_human(&output, true, replacements);
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("first line\ncafé?[31mforged?\nlast line\n"),
        "{output:?}"
    );
}

#[rstest::rstest]
#[case::path_only(&[])]
#[case::path_takes_precedence_over_blank_query(&[" \t "])]
#[tokio::test]
async fn read_page_json_keeps_server_text(#[case] positional: &[&str]) {
    let body = json!({"path": TEXT, "workspace": "ws", "project": "proj", "title": TEXT,
        "body": "first\n\u{1b}[31m\r\u{202e}\u{2066}\u{2028}\u{2029}\nlast", "frontmatter": {}});
    let fixture = Fixture::json("/admin/read-page", body.clone()).await;
    let root = tempfile::tempdir().unwrap();
    let mut args = vec![
        "read-page",
        "--workspace",
        "ws",
        "--project",
        "proj",
        "--path",
        "notes/a.md",
        "--json",
    ];
    args.extend_from_slice(positional);
    let output = cli(root.path(), &fixture.url, &args).await;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        body
    );
}

fn telemetry_report() -> Value {
    json!({"workspace": "ws", "project": "proj", "generated_at": "2026-01-01T00:00:00Z",
        "since_created_at": 0, "summary": TEXT, "params": {"since_days": 30, "top_limit": 10},
        "aggregate": {"run_count": 0, "runs_with_learning_proposals": 0,
            "proposals_by_status": [], "proposals_by_operation": [], "proposals_by_edit_mode": [],
            "proposals_by_kind": [], "maintenance_proposals_by_kind": [],
            "top_targets": [{"key": TEXT, "count": 1}], "rejections_by_reason": [],
            "repeated_rejection_fingerprints": [], "rejected_targets": []},
        "terminal_rates": {"denominator": 0, "approved_rate": 0.0, "rejected_rate": 0.0,
            "conflict_rate": 0.0, "failed_rate": 0.0},
        "findings": [{"kind": TEXT, "severity": TEXT, "message": TEXT}], "blind_spots": []})
}

fn curator_report() -> Value {
    json!({"workspace": "ws", "project": "proj", "generated_at": "2026-01-01T00:00:00Z",
        "dry_run": true, "summary": TEXT, "params": ai_memory_consolidate::CuratorParams::default(),
        "findings": [{"kind": TEXT, "severity": TEXT, "message": TEXT, "pages": []}]})
}

#[rstest::rstest]
#[case::auto_improve(
    &["auto-improve", "--workspace", "ws", "--project", "proj", "--session-id", "session"],
    "/admin/auto-improve", json!({"run_id": TEXT, "approval_required": true,
        "approval_policy": TEXT, "session_id": "session", "summary": "summary", "warnings": [],
        "rejected_candidates_count": 0, "proposals": [{"id": TEXT, "sidecar_path": TEXT,
            "status": TEXT, "page_id": TEXT}, {"id": TEXT, "sidecar_path": TEXT,
            "status": TEXT, "page_id": null}], "skipped": [{"target_path": TEXT, "reason": TEXT}]}), 11)]
#[case::telemetry(
    &["auto-improve-report", "--workspace", "ws", "--project", "proj"],
    "/admin/auto-improve/report", telemetry_report(), 5)]
#[case::telemetry_staged(
    &["auto-improve-report", "--workspace", "ws", "--project", "proj", "--stage"],
    "/admin/auto-improve/report", json!({"run_id": TEXT, "proposal_ids": [TEXT],
        "sidecar_paths": [TEXT], "report": telemetry_report(),
        "skipped": [{"target_path": TEXT, "reason": TEXT}]}), 6)]
#[case::curator(
    &["curator", "--workspace", "ws", "--project", "proj"],
    "/admin/curator", curator_report(), 4)]
#[case::curator_staged(
    &["curator", "--workspace", "ws", "--project", "proj", "--stage"],
    "/admin/curator", json!({"run_id": TEXT, "proposal_ids": [TEXT], "sidecar_paths": [TEXT],
        "report": curator_report(), "skipped": [{"target_path": TEXT, "reason": TEXT}]}), 5)]
#[case::move_project(
    &["move-project", "--from-workspace", "ws", "--project", "proj", "--to-workspace", "other", "--confirm"],
    "/admin/move-project", json!({"project": TEXT, "pages_copied": 1,
        "from": format!("ws/{TEXT}"), "manifest_warning": TEXT, "pages_skipped": [TEXT],
        "conflicts": [{"path": TEXT, "moved_to": TEXT}]}), 5)]
#[case::move_session(
    &["move-session", ID, "--to", "proj"], "/admin/move-session",
    json!({"session_id": TEXT, "from": {"workspace": TEXT, "project": TEXT},
        "to": {"workspace": TEXT, "project": TEXT}, "page": TEXT,
        "cwd_warning": TEXT, "manifest_warning": TEXT}), 8)]
#[case::profile_review(
    &["profile", "review"], "/admin/profile/review", json!({"share": TEXT,
        "entries": [{"path": TEXT, "statement": TEXT, "last_seen": TEXT, "managed": true,
            "evidence": [{"quote": TEXT, "project": TEXT}]}],
        "waiting": [{"statement": TEXT, "projects": 1, "needs": 2}],
        "pending_updates": [TEXT], "hand_edited": [TEXT], "forgotten": [TEXT]}), 10)]
#[case::profile_rebuild(
    &["profile", "rebuild"], "/admin/profile/rebuild", json!({"share": TEXT,
        "projects_harvested": 0, "candidates_added": 0, "entries_written": 0,
        "entries_unchanged": 0, "skipped_manual": [TEXT], "llm_calls": 0,
        "llm_fallbacks": 0, "errors": [TEXT]}), 3)]
#[tokio::test]
async fn report_server_fields_are_inert(
    #[case] args: &[&str],
    #[case] path: &str,
    #[case] body: Value,
    #[case] replacements: usize,
) {
    let fixture = Fixture::json(path, body).await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(root.path(), &fixture.url, args).await,
        true,
        replacements,
    );
}

#[tokio::test]
async fn bootstrap_stdout_and_warning() {
    let fixture = Fixture::json(
        "/admin/bootstrap",
        json!({"sources_collected": 1,
        "sources_sent": 1, "sources_dropped": 0, "sources_by_kind": {"git_commits": 0,
            "readme": 1, "doc_files": 0, "module_headers": 0, "project_rules": 0},
        "estimated_input_tokens": 10, "pages_written": [TEXT], "rationale": TEXT,
        "dry_run": false, "llm_chunks": 1, "manifest_warning": TEXT}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("README.md"), "Fixture project\n").unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &[
                "bootstrap",
                "--workspace",
                "ws",
                "--project",
                "proj",
                "--exclude-git",
            ],
        )
        .await,
        true,
        3,
    );
}

#[tokio::test]
async fn doctor_identity() {
    let fixture = Fixture::start(|_| {
        Router::new()
            .route(
                "/admin/sessions/by-agent",
                any(|| async { Json(json!({"by_agent": [{"agent": TEXT, "sessions": 1}]})) }),
            )
            .route(
                "/identity",
                any(|| async {
                    Json(json!({"version": TEXT, "level": TEXT,
            "operator": TEXT, "distinguishes_operators": true}))
                }),
            )
            .route(
                "/admin/project-coordinate",
                any(|| async {
                    Json(json!({"workspace": "ws",
            "requested_name": TEXT, "status": "exact", "current_name": TEXT,
            "rename_eligible": false, "candidate_count": 1}))
                }),
            )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &["doctor", "--workspace", "ws", "--project", "proj"],
        )
        .await,
        true,
        6,
    );
}

#[rstest::rstest]
#[case::status(&["status"])]
#[case::status_json(&["status", "--json"])]
#[case::doctor(&["doctor"])]
#[case::doctor_json(&["doctor", "--json"])]
#[tokio::test]
async fn diagnostic_reports_accept_a_closed_stdout(#[case] args: &[&str]) {
    let fixture = Fixture::json(
        "/admin/status",
        json!({"version": "fixture", "data_dir": "/data", "db_path": "/data/memory.sqlite",
            "bind": "127.0.0.1:0", "counts": {"pages_latest": 0, "pages_all": 0,
                "sessions": 0, "observations": 0}}),
    )
    .await;
    let output = run_with_closed_stdout(&fixture.url, args).await;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[rstest::rstest]
#[case::read_page(
    "/admin/read-page",
    json!({"path": "notes/a.md", "title": "A", "body": "line\n", "frontmatter": {}}),
    &["read-page", "--workspace", "w", "--project", "p", "--path", "notes/a.md"],
)]
#[case::read_page_json(
    "/admin/read-page",
    json!({"path": "notes/a.md", "title": "A", "body": "line\n", "frontmatter": {}}),
    &["read-page", "--workspace", "w", "--project", "p", "--path", "notes/a.md", "--json"],
)]
#[case::search(
    "/admin/search",
    json!([{"path": "notes/a.md", "title": "A", "snippet": "line", "rank": 1.0}]),
    &["search", "--global", "line"],
)]
#[case::search_json(
    "/admin/search",
    json!([{"path": "notes/a.md", "title": "A", "snippet": "line", "rank": 1.0}]),
    &["search", "--global", "--json", "line"],
)]
#[case::recent(
    "/admin/recent",
    json!([{"path": "notes/a.md", "title": "A", "snippet": "line",
        "updated_at": "2026-10-17T15:10:00Z"}]),
    &["recent", "--global"],
)]
#[case::recent_json(
    "/admin/recent",
    json!([{"path": "notes/a.md", "title": "A", "snippet": "line",
        "updated_at": "2026-10-17T15:10:00Z"}]),
    &["recent", "--global", "--json"],
)]
#[case::list_projects(
    "/api/v1/projects",
    json!([{"workspace_name": "w", "project_name": "p", "page_count": 1,
        "last_updated": null}]),
    &["list-projects"],
)]
#[case::list_projects_json(
    "/api/v1/projects",
    json!([{"workspace_name": "w", "project_name": "p", "page_count": 1,
        "last_updated": null}]),
    &["list-projects", "--json"],
)]
#[tokio::test]
async fn page_readers_accept_a_closed_stdout(
    #[case] path: &str,
    #[case] body: Value,
    #[case] args: &[&str],
) {
    let fixture = Fixture::json(path, body).await;
    let output = run_with_closed_stdout(&fixture.url, args).await;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[rstest::rstest]
#[case::checkpoints(
    "/admin/checkpoints",
    json!([{"oid": "oid", "short_oid": "abc", "time": 0, "summary": "checkpoint"}]),
    &["checkpoints"],
)]
#[case::handoffs(
    "/admin/handoffs",
    json!({"handoffs": [{"id": ID, "from_agent": "codex", "created_at_ms": 0}]}),
    &["handoffs", "--workspace", "ws", "--project", "proj"],
)]
#[case::workstreams(
    "/workstream/recent",
    json!([{"workstream_id": ID, "name": "fixture", "created_at": "2026-01-01T00:00:00Z",
        "last_active_at": "2026-01-01T00:00:00Z", "current": true}]),
    &["workstreams", "--workspace", "ws", "--project", "proj"],
)]
#[case::workstream_search(
    "/workstream/11111111-2222-4333-8444-555555555555/events",
    json!([{"sequence": 1, "event_id": "event", "agent": "codex", "native_session_id": "native",
        "kind": "message", "role": "user", "content": "sample"}]),
    &["workstream-search", "--workstream-id", ID],
)]
#[tokio::test]
async fn history_reports_accept_a_closed_stdout(
    #[case] path: &str,
    #[case] body: Value,
    #[case] args: &[&str],
    #[values(false, true)] json: bool,
) {
    let fixture = Fixture::json(path, body).await;
    let mut args = args.to_vec();
    if json {
        args.push("--json");
    }
    let output = run_with_closed_stdout(&fixture.url, &args).await;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

/// The rest of the read-only reports (#2753), plus the `--expire-all` summary,
/// which prints after the expiry already happened: a panic there would turn a
/// completed sweep into exit 101. `call` is left out because it needs a live
/// MCP endpoint rather than a JSON route.
#[rstest::rstest]
#[case::auto_improve_report(
    &["auto-improve-report", "--workspace", "ws", "--project", "proj"],
    vec![("/admin/auto-improve/report", telemetry_report())])]
#[case::auto_improve_report_json(
    &["auto-improve-report", "--workspace", "ws", "--project", "proj", "--json"],
    vec![("/admin/auto-improve/report", telemetry_report())])]
#[case::auto_improve_report_staged(
    &["auto-improve-report", "--workspace", "ws", "--project", "proj", "--stage"],
    vec![("/admin/auto-improve/report", json!({"run_id": "run", "proposal_ids": ["p"],
        "sidecar_paths": ["s"], "report": telemetry_report()}))])]
#[case::curator(
    &["curator", "--workspace", "ws", "--project", "proj"],
    vec![("/admin/curator", curator_report())])]
#[case::curator_json(
    &["curator", "--workspace", "ws", "--project", "proj", "--json"],
    vec![("/admin/curator", curator_report())])]
#[case::curator_staged(
    &["curator", "--workspace", "ws", "--project", "proj", "--stage"],
    vec![("/admin/curator", json!({"run_id": "run", "proposal_ids": ["p"],
        "sidecar_paths": ["s"], "report": curator_report()}))])]
#[case::pending_writes_list(
    &["pending-writes", "list", "--workspace", "ws", "--project", "proj"],
    vec![("/admin/pending-writes", json!([{"id": "p", "status": "pending",
        "operation": "create", "target_path": "notes/a.md", "kind": "rule",
        "title": "title", "confidence": 0.9}]))])]
#[case::pending_writes_list_json(
    &["pending-writes", "list", "--workspace", "ws", "--project", "proj", "--json"],
    vec![("/admin/pending-writes", json!([]))])]
#[case::pending_writes_show(
    &["pending-writes", "show", "proposal", "--workspace", "ws", "--project", "proj"],
    vec![("/admin/pending-writes/proposal", json!({"summary": {"id": "proposal",
        "status": "pending", "operation": "create", "target_path": "notes/a.md",
        "kind": "rule", "title": "title", "confidence": 0.9}, "rationale": "why",
        "body_markdown": "body", "events": []}))])]
#[case::pending_writes_diff(
    &["pending-writes", "diff", "proposal", "--workspace", "ws", "--project", "proj"],
    vec![("/admin/pending-writes/proposal/diff", json!({"diff": "+line\n"}))])]
#[case::message_list(
    &["message", "list", "--workspace", "ws", "--project", "proj"],
    vec![("/admin/messages", json!({"messages": [message()]}))])]
#[case::message_list_json(
    &["message", "list", "--workspace", "ws", "--project", "proj", "--json"],
    vec![("/admin/messages", json!({"messages": [message()]}))])]
#[case::audit_contamination(
    &["audit-contamination"],
    vec![("/admin/audit-contamination", json!({"findings": [{"check": "session_wrong_bucket",
        "confidence": "high", "entity_kind": "session", "entity_id": "s",
        "landed_workspace": "ws", "landed_project": "proj"}]}))])]
#[case::audit_contamination_json(
    &["audit-contamination", "--json"],
    vec![("/admin/audit-contamination", json!({}))])]
#[case::user_list(
    &["user", "list"],
    vec![("/admin/users", json!({"users": [{"id": "user", "username": "user",
        "name": "Name", "role": "member", "created_at": 0}]}))])]
#[case::user_list_json(
    &["user", "list", "--json"],
    vec![("/admin/users", json!({"users": []}))])]
#[case::api_key_list(
    &["api-key", "list"],
    vec![("/admin/api-credentials", json!({"credentials": [{"id": "key",
        "user_id": "user", "label": "label", "preview": "aim_", "created_at": 0}]}))])]
#[case::api_key_list_json(
    &["api-key", "list", "--json"],
    vec![("/admin/api-credentials", json!({"credentials": []}))])]
#[case::user_grants(
    &["user", "grants"],
    vec![("/admin/projects/grants", json!({"grants": [{"username": "user",
        "workspace": "ws", "project": "proj", "level": "read"}]}))])]
#[case::project_grants_json(
    &["project", "grants", "--workspace", "ws", "--project", "proj", "--json"],
    vec![("/admin/projects/grants", json!({"grants": []}))])]
#[case::show_json(
    &["show", "--json", "--no-scan"],
    vec![("/api/v1/projects", json!([{"workspace_name": "ws", "project_name": "proj",
        "page_count": 1}]))])]
#[case::profile_status(
    &["profile", "status"], vec![("/admin/profile/status", profile_status())])]
#[case::profile_list(
    &["profile", "list"],
    vec![("/admin/profile/list", json!({"scope": {"workspace": "ws", "project": "proj"},
        "entries": [{"path": "p", "statement": "s", "applies_to": [], "enforced_by": false}]}))])]
#[case::profile_show(
    &["profile", "show", "notes/a.md"],
    vec![("/admin/profile/status", profile_status()),
        ("/admin/read-page", json!({"path": "notes/a.md", "body": "body"}))])]
#[case::profile_review(
    &["profile", "review"],
    vec![("/admin/profile/review", json!({"share": "local", "entries": [],
        "waiting": [], "pending_updates": [], "hand_edited": [], "forgotten": []}))])]
#[case::handoffs_expire_all(
    &["handoffs", "--workspace", "ws", "--project", "proj", "--expire-all", "--confirm"],
    vec![("/admin/handoffs/expire", json!({"expired": 2}))])]
#[case::message_send(
    &["message", "send", "--to-workspace", "ws", "--to-project", "proj", "body"],
    vec![("/admin/messages/send", json!({"message_id": ID}))])]
#[case::message_send_json(
    &["message", "send", "--to-workspace", "ws", "--to-project", "proj", "--json", "body"],
    vec![("/admin/messages/send", json!({"message_id": ID}))])]
#[case::message_pop_empty(
    &["message", "pop", "--workspace", "ws", "--project", "proj"],
    vec![("/admin/messages/pop", json!({"message": null}))])]
#[case::message_pop_empty_json(
    &["message", "pop", "--workspace", "ws", "--project", "proj", "--json"],
    vec![("/admin/messages/pop", json!({"message": null}))])]
#[case::message_cancel(
    &["message", "cancel", "--workspace", "ws", "--project", "proj", "--all"],
    vec![("/admin/messages/cancel", json!({"cancelled": 1}))])]
#[case::message_cancel_json(
    &["message", "cancel", "--workspace", "ws", "--project", "proj", "--all", "--json"],
    vec![("/admin/messages/cancel", json!({"cancelled": 1}))])]
#[case::message_purge(
    &["message", "purge", "--older-than-days", "30"],
    vec![("/admin/messages/purge", json!({"dry_run": true, "removed": 0, "projects": []}))])]
#[case::message_purge_json(
    &["message", "purge", "--older-than-days", "30", "--json"],
    vec![("/admin/messages/purge", json!({"dry_run": true, "removed": 0, "projects": []}))])]
#[tokio::test]
async fn read_only_reports_accept_a_closed_stdout(
    #[case] args: &[&str],
    #[case] routes: Vec<(&'static str, Value)>,
) {
    let fixture = Fixture::start(|_| {
        routes
            .into_iter()
            .fold(Router::new(), |router, (path, body)| {
                router.route(path, any(move || async { Json(body) }))
            })
    })
    .await;
    let output = run_with_closed_stdout(&fixture.url, args).await;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[rstest::rstest]
#[case::human(&[])]
#[case::json(&["--json"])]
#[tokio::test]
async fn check_diff_accepts_a_closed_stdout(#[case] output_flags: &[&str]) {
    let repo = tempfile::tempdir().unwrap();
    git2::Repository::init(repo.path()).unwrap();
    let fixture = Fixture::json("/api/v1/source-files", json!([])).await;
    let mut args = vec![
        "check-diff",
        "--repo",
        repo.path().to_str().unwrap(),
        "--workspace",
        "ws",
        "--project",
        "proj",
    ];
    args.extend_from_slice(output_flags);

    let output = run_with_closed_stdout(&fixture.url, &args).await;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[rstest::rstest]
#[case::saved(&[])]
#[case::preview(&["--dry-run"])]
#[tokio::test]
async fn lint_accepts_a_closed_stdout(#[case] flags: &[&str]) {
    let fixture = Fixture::json(
        "/admin/lint",
        json!({"findings": [{"kind": "broken_link", "severity": "warning"}]}),
    )
    .await;
    let mut args = vec!["lint", "--workspace", "ws", "--project", "proj", "--no-llm"];
    args.extend_from_slice(flags);
    let output = run_with_closed_stdout(&fixture.url, &args).await;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

/// A popped message is already claimed and there is no unclaim, so a closed
/// stdout must neither panic (exit 101) nor pass for success: the output goes
/// to stderr and the command fails naming the claimed id (#3292).
#[rstest::rstest]
#[case::human(&[])]
#[case::json(&["--json"])]
#[tokio::test]
async fn message_pop_keeps_the_claimed_message_when_stdout_is_closed(
    #[case] output_flags: &[&str],
) {
    let mut message = message();
    message["id"] = json!(ID);
    message["body"] = json!("the only copy of this body");
    let fixture = Fixture::json("/admin/messages/pop", json!({"message": message})).await;
    let mut args = vec!["message", "pop", "--workspace", "ws", "--project", "proj"];
    args.extend_from_slice(output_flags);

    let output = run_with_closed_stdout(&fixture.url, &args).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the only copy of this body"), "{stderr}");
    assert!(
        stderr.contains(&format!("Message {ID} was claimed from ws/proj's inbox")),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

/// Non-broken-pipe stdout write failures (such as a full device) happen after
/// the server has already claimed the message, so the CLI must still fall back
/// to stderr, identify the claimed message and inbox, and preserve the OS error
/// (#3476).
#[cfg(target_os = "linux")]
#[rstest::rstest]
#[case::human(&[])]
#[case::json(&["--json"])]
#[tokio::test]
async fn message_pop_keeps_the_claimed_message_when_stdout_is_full(#[case] output_flags: &[&str]) {
    let mut message = message();
    message["id"] = json!(ID);
    message["body"] = json!("the only copy of this body");
    let fixture = Fixture::json("/admin/messages/pop", json!({"message": message})).await;
    let mut args = vec!["message", "pop", "--workspace", "ws", "--project", "proj"];
    args.extend_from_slice(output_flags);

    let root = tempfile::tempdir().unwrap();
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        command(root.path(), &fixture.url, &args)
            .env("RUST_LOG", "off")
            .stdout(std::process::Stdio::from(full))
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output(),
    )
    .await
    .expect("CLI exceeded the fixture deadline")
    .unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the only copy of this body"), "{stderr}");
    assert!(
        stderr.contains(&format!("Message {ID} was claimed from ws/proj's inbox")),
        "{stderr}"
    );
    assert!(
        stderr.contains("No space left on device") || stderr.contains("os error 28"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

/// A token or temporary password is shown once. When stdout is closed the
/// command fails with the command that issues a new one, and never moves the
/// secret to stderr (#3292).
#[rstest::rstest]
#[case::api_key_add(
    &["api-key", "add", "--username", "user", "--label", "label"], "/admin/api-credentials",
    json!({"credential": {"id": "key-1", "user_id": "user", "label": "label", "created_at": 0},
        "token": "aim_fixture_secret"}),
    "aim_fixture_secret", "ai-memory api-key rotate key-1")]
#[case::user_add(
    &["user", "add-human", "--username", "user"], "/admin/human-users",
    json!({"user": {"id": "user", "username": "user", "created_at": 0},
        "temporary_password": "fixture-temporary-secret"}),
    "fixture-temporary-secret", "ai-memory user reset-password user")]
#[tokio::test]
async fn one_time_secrets_fail_when_stdout_is_closed(
    #[case] args: &[&str],
    #[case] path: &str,
    #[case] body: Value,
    #[case] secret: &str,
    #[case] remedy: &str,
    #[values(false, true)] json: bool,
) {
    let fixture = Fixture::json(path, body).await;
    let mut args = args.to_vec();
    if json {
        args.push("--json");
    }
    let output = run_with_closed_stdout(&fixture.url, &args).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(remedy), "{stderr}");
    assert!(!stderr.contains(secret), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

/// A write that fails for another reason than a closed pipe (a full device)
/// loses the one-time secret too, so the error must still name the remedy and
/// never move the secret to stderr (#3476).
#[cfg(target_os = "linux")]
#[rstest::rstest]
#[case::api_key_add(
    &["api-key", "add", "--username", "user", "--label", "label"], "/admin/api-credentials",
    json!({"credential": {"id": "key-1", "user_id": "user", "label": "label", "created_at": 0},
        "token": "aim_fixture_secret"}),
    "aim_fixture_secret", "ai-memory api-key rotate key-1")]
#[case::user_add(
    &["user", "add-human", "--username", "user"], "/admin/human-users",
    json!({"user": {"id": "user", "username": "user", "created_at": 0},
        "temporary_password": "fixture-temporary-secret"}),
    "fixture-temporary-secret", "ai-memory user reset-password user")]
#[tokio::test]
async fn one_time_secrets_name_the_remedy_when_stdout_is_full(
    #[case] args: &[&str],
    #[case] path: &str,
    #[case] body: Value,
    #[case] secret: &str,
    #[case] remedy: &str,
    #[values(false, true)] json: bool,
) {
    let fixture = Fixture::json(path, body).await;
    let mut args = args.to_vec();
    if json {
        args.push("--json");
    }
    let root = tempfile::tempdir().unwrap();
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        command(root.path(), &fixture.url, &args)
            .env("RUST_LOG", "off")
            .stdout(std::process::Stdio::from(full))
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output(),
    )
    .await
    .expect("CLI exceeded the fixture deadline")
    .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(remedy), "{stderr}");
    assert!(
        stderr.contains("No space left on device") || stderr.contains("os error 28"),
        "{stderr}"
    );
    assert!(!stderr.contains(secret), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

async fn run_with_closed_stdout(url: &str, args: &[&str]) -> Output {
    let root = tempfile::tempdir().unwrap();
    // Close the reader before spawning the CLI so the first write fails every time.
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    tokio::time::timeout(
        Duration::from_secs(30),
        command(root.path(), url, args)
            .env("RUST_LOG", "off")
            .stdout(std::process::Stdio::from(writer))
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output(),
    )
    .await
    .expect("CLI exceeded the fixture deadline")
    .unwrap()
}

#[tokio::test]
async fn status_server_fields() {
    let fixture = Fixture::json("/admin/status", json!({"version": TEXT, "data_dir": TEXT,
        "db_path": TEXT, "bind": TEXT, "counts": {"pages_latest": 0, "pages_all": 0,
            "sessions": 0, "observations": 0},
        "wiki_format": {"backup_archive": TEXT, "backup_archive_bytes": 10},
        "consolidation": {"failed": 1, "failed_sessions": [{"session_id": TEXT, "last_error": TEXT}]},
        "derived": {"pages_rows": 0, "pages_fts_rows": 0, "observations_rows": 0,
            "observations_fts_rows": 0, "latest_pages_missing_embeddings": 0, "embedding_rows": 0,
            "embedding_triples": [{"provider": TEXT, "model": TEXT, "dim": 1, "count": 1}],
            "typed_links_from_latest_pages": [[TEXT, 1]], "links_from_latest_pages": 0,
            "unresolved_links_from_latest_pages": 0, "stale_links_from_latest_pages": 0},
        "providers": {"llm": {"status": "error", "provider": TEXT, "model": TEXT,
            "last_error_message": TEXT, "retry_hint": TEXT}, "embedding": {"status": "disabled"},
            "llm_candidates": [{"provider": TEXT, "model": TEXT, "last_selected": false,
                "last_error_class": TEXT}], "llm_task_chains": [{"task": "rerank", "provider": TEXT,
                "model": TEXT, "status": "error", "candidates": [{"provider": TEXT, "model": TEXT,
                    "last_selected": false, "last_error_class": TEXT}]}]}})).await;
    let root = tempfile::tempdir().unwrap();
    assert_human(&cli(root.path(), &fixture.url, &["status"]).await, true, 20);
}

#[rstest::rstest]
#[case::success(false)]
#[case::error(true)]
#[tokio::test]
async fn finalize_session(#[case] error: bool) {
    let fixture = Fixture::start(|_| {
        Router::new()
            .route(
                "/admin/open-sessions",
                any(|| async {
                    Json(json!({"sessions": [{
            "session_id": TEXT, "cwd": null}]}))
                }),
            )
            .route(
                "/hook/batch",
                any(move || async move {
                    if error {
                        (StatusCode::BAD_GATEWAY, TEXT.to_owned())
                    } else {
                        (StatusCode::OK, json!({"accepted": 1}).to_string())
                    }
                }),
            )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &[
                "finalize-session",
                "--workspace",
                "ws",
                "--project",
                "proj",
                "--all",
            ],
        )
        .await,
        !error,
        1,
    );
}

#[rstest::rstest]
#[case::complete(true)]
#[case::separate_code(false)]
#[tokio::test]
async fn oidc_device_display(#[case] complete: bool) {
    let fixture = Fixture::start(|url| {
        let discovery = json!({"device_authorization_endpoint": format!("{url}/device"),
            "token_endpoint": format!("{url}/token")});
        let mut device = json!({"device_code": "synthetic-code", "user_code": TEXT,
            "verification_uri": TEXT});
        if complete {
            device["verification_uri_complete"] = json!(TEXT);
        }
        Router::new()
            .route(
                "/.well-known/openid-configuration",
                any(move || async { Json(discovery) }),
            )
            .route("/device", any(move || async { Json(device) }))
            .route(
                "/token",
                any(|| async {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": "access_denied"})),
                    )
                }),
            )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &[
                "auth",
                "login",
                "oidc-device",
                "--issuer",
                &fixture.url,
                "--client-id",
                "synthetic-client",
            ],
        )
        .await,
        false,
        if complete { 1 } else { 2 },
    );
}

#[tokio::test]
async fn unicode_terminal_controls() {
    let text = "café\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2066}\u{2067}\u{2068}\u{2069}\u{2028}\u{2029}end";
    let fixture = Fixture::json(
        "/admin/read-page",
        json!({"path": "notes/a.md",
        "title": text, "body": "first\nlast\n", "frontmatter": {}}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let output = cli(
        root.path(),
        &fixture.url,
        &[
            "read-page",
            "--workspace",
            "ws",
            "--project",
            "proj",
            "--path",
            "notes/a.md",
        ],
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("café???????????end\n"), "{stdout:?}");
    assert!(stdout.contains("first\nlast\n"), "{stdout:?}");
}

fn message() -> Value {
    json!({"id": TEXT, "to_workspace_id": TEXT, "to_project_id": TEXT,
        "from_workspace_id": TEXT, "from_project_id": TEXT, "from_agent": TEXT,
        "from_owner_user": TEXT, "subject": TEXT, "body": TEXT, "state": "pending",
        "created_at": TEXT})
}

#[rstest::rstest]
#[case::inbox(false)]
#[case::outbox(true)]
#[tokio::test]
async fn message_list(#[case] outbox: bool) {
    let fixture = Fixture::json("/admin/messages", json!({"messages": [message()]})).await;
    let root = tempfile::tempdir().unwrap();
    let mut args = vec!["message", "list", "--workspace", "ws", "--project", "proj"];
    if outbox {
        args.push("--outbox");
    }
    assert_human(&cli(root.path(), &fixture.url, &args).await, true, 4);
}

/// `--omit-body` prints each body's length, and drops a body that an older
/// server sends anyway.
#[rstest::rstest]
#[case::new_server(json!({"body_chars": 11}))]
#[case::older_server(json!({"body": "hidden text"}))]
#[tokio::test]
async fn message_list_without_bodies(#[case] fields: Value) {
    let mut message = message();
    let entry = message.as_object_mut().unwrap();
    entry.remove("body");
    entry.extend(fields.as_object().unwrap().clone());
    let fixture = Fixture::json("/admin/messages", json!({"messages": [message]})).await;
    let root = tempfile::tempdir().unwrap();
    let args = [
        "message",
        "list",
        "--workspace",
        "ws",
        "--project",
        "proj",
        "--omit-body",
    ];
    let output = cli(root.path(), &fixture.url, &args).await;
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("    body: 11 characters\n"), "{stdout:?}");
    assert!(!stdout.contains("hidden text"), "{stdout:?}");

    let json_args = [&args[..], &["--json"]].concat();
    let output = cli(root.path(), &fixture.url, &json_args).await;
    assert!(output.status.success(), "{output:?}");
    let listed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listed[0]["body_chars"], 11, "{listed}");
    assert!(listed[0].get("body").is_none(), "{listed}");
}

#[tokio::test]
async fn message_send() {
    let fixture = Fixture::json("/admin/messages/send", json!({"message_id": TEXT})).await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &[
                "message",
                "send",
                "--from-workspace",
                "ws",
                "--from-project",
                "proj",
                "--to-workspace",
                "other",
                "--to-project",
                "other",
                "body",
            ],
        )
        .await,
        true,
        1,
    );
}

#[rstest::rstest]
#[case::existing_controls(false)]
#[case::unicode_controls(true)]
#[tokio::test]
async fn message_pop_body(#[case] unicode: bool) {
    let mut message = message();
    if unicode {
        message["body"] = json!("first\n\t\u{202e}\u{2066}\u{2028}\u{2029}last\n");
    }
    let fixture = Fixture::json("/admin/messages/pop", json!({"message": message})).await;
    let root = tempfile::tempdir().unwrap();
    let output = cli(
        root.path(),
        &fixture.url,
        &["message", "pop", "--workspace", "ws", "--project", "proj"],
    )
    .await;
    assert_human(&output, true, if unicode { 7 } else { 8 });
    if unicode {
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("first\n\t????last\n"),
            "{output:?}"
        );
    }
}

fn profile_status() -> Value {
    json!({"enabled": TEXT, "share": TEXT, "effective_share": TEXT,
        "distinguishes_operators": false, "min_projects": 1, "inject_on_session_start": true,
        "digest_max_bytes": 100, "baseline_max_bytes": 100, "apply_max_lines": 10,
        "llm": false, "scope": {"workspace": TEXT, "project": TEXT}, "entries": 1,
        "digest_bytes": 10, "contribute_opt_outs": [{"workspace": TEXT, "project": TEXT}]})
}

#[tokio::test]
async fn message_pop_notice() {
    let fixture = Fixture::json(
        "/admin/messages/pop",
        json!({"message": message(), "security_notice": TEXT}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &["message", "pop", "--workspace", "ws", "--project", "proj"],
        )
        .await,
        true,
        9,
    );
}

#[tokio::test]
async fn profile_status_fields() {
    let fixture = Fixture::json("/admin/profile/status", profile_status()).await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(root.path(), &fixture.url, &["profile", "status"]).await,
        true,
        7,
    );
}

#[rstest::rstest]
#[case::show("show")]
#[case::forget("forget")]
#[tokio::test]
async fn profile_page(#[case] command: &str) {
    let fixture = Fixture::start(|_| {
        Router::new()
            .route(
                "/admin/profile/status",
                any(|| async { Json(profile_status()) }),
            )
            .route(
                "/admin/read-page",
                any(|| async { Json(json!({"path": TEXT, "body": TEXT})) }),
            )
            .route(
                "/admin/delete-page",
                any(|| async { Json(json!({"path": TEXT, "deleted": true})) }),
            )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &["profile", command, "notes/a.md"],
        )
        .await,
        true,
        if command == "show" { 4 } else { 1 },
    );
}

#[tokio::test]
async fn profile_apply_preview() {
    let fixture = Fixture::json(
        "/admin/profile/apply",
        json!({"consume": true,
        "lines": [TEXT, "legitimate second line"], "omitted": 0}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &["profile", "apply", "--dry-run"],
        )
        .await,
        true,
        1,
    );
}

#[rstest::rstest]
#[case::discovery(true)]
#[case::poll(false)]
#[tokio::test]
async fn oidc_error_body(#[case] discovery_error: bool) {
    let fixture = Fixture::start(|url| {
        let discovery = json!({"device_authorization_endpoint": format!("{url}/device"),
            "token_endpoint": format!("{url}/token")});
        Router::new()
            .route(
                "/.well-known/openid-configuration",
                any(move || async move {
                    if discovery_error {
                        (StatusCode::BAD_GATEWAY, TEXT.to_owned())
                    } else {
                        (StatusCode::OK, discovery.to_string())
                    }
                }),
            )
            .route(
                "/device",
                any(|| async {
                    Json(json!({"device_code": "synthetic-code",
                "user_code": "TEST", "verification_uri": "https://example.test/verify"}))
                }),
            )
            .route(
                "/token",
                any(|| async { (StatusCode::BAD_REQUEST, Json(json!({"error": TEXT}))) }),
            )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let output = cli(
        root.path(),
        &fixture.url,
        &[
            "auth",
            "login",
            "oidc-device",
            "--issuer",
            &fixture.url,
            "--client-id",
            "synthetic-client",
        ],
    )
    .await;
    assert_human(&output, false, if discovery_error { 0 } else { 1 });
    if discovery_error {
        // The provider error scrubber already removes ANSI colors; CR still needs rendering protection.
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("caféforged?"),
            "{output:?}"
        );
    }
}

#[rstest::rstest]
#[case::reply(false)]
#[case::error(true)]
#[tokio::test]
async fn provider_response(#[case] error: bool) {
    let fixture = Fixture::start(|_| {
        Router::new().route(
            "/v1/chat/completions",
            any(move || async move {
                if error {
                    (StatusCode::BAD_REQUEST, TEXT.to_owned())
                } else {
                    (
                        StatusCode::OK,
                        json!({"model": TEXT, "choices": [{"message": {"role": "assistant",
            "content": format!("first line\n{TEXT}\nlast line\n")}}]})
                        .to_string(),
                    )
                }
            }),
        )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let output = cli(
        root.path(),
        &fixture.url,
        &[
            "llm-test",
            "--provider",
            "openai-compat",
            "--model",
            "fixture-model",
            "--prompt",
            "test",
            "--base-url",
            &fixture.url,
            "--api-key",
            "synthetic-key",
        ],
    )
    .await;
    assert_human(&output, !error, if error { 0 } else { 2 });
    if error {
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("caféforged?"),
            "{output:?}"
        );
    }
}

#[tokio::test]
async fn handoffs_expire_all_emits_json_when_requested() {
    let report = json!({"expired": 2, "workspace": "ws", "project": "proj"});
    let fixture = Fixture::json("/admin/handoffs/expire", report.clone()).await;
    let root = tempfile::tempdir().unwrap();
    let output = cli(
        root.path(),
        &fixture.url,
        &[
            "handoffs",
            "--workspace",
            "ws",
            "--project",
            "proj",
            "--expire-all",
            "--confirm",
            "--json",
        ],
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        report
    );
}

#[tokio::test]
async fn handoff_refusal_stderr() {
    let fixture = Fixture::start(|_| {
        Router::new()
            .route(
                "/hook/batch",
                any(|| async { Json(json!({"accepted": 1})) }),
            )
            .route(
                "/handoff",
                any(|| async { (StatusCode::FORBIDDEN, format!("{TEXT}tail")) }),
            )
    })
    .await;
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input.json");
    std::fs::write(
        &input,
        json!({"session_id": ID, "cwd": root.path()}).to_string(),
    )
    .unwrap();
    let mut cmd = command(
        root.path(),
        &fixture.url,
        &["hook", "--agent", "codex", "--event", "session-start"],
    );
    cmd.stdin(std::fs::File::open(input).unwrap());
    let output = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .unwrap()
        .unwrap();
    wait_for_boot_backfill(&root.path().join("data")).await;
    assert_human(&output, true, 1);
}

/// The first `session-start` in a checkout leaves a detached boot backfill
/// running after the hook exits. Removing the data dir under it lets the
/// worker recreate `data/logs` in the shared temp dir, so wait until it
/// releases the in-flight claim the hook took for it. Best effort: the
/// worker's own server probe may take up to 30 s on a loaded host, and a
/// leftover log directory is not worth failing this test over.
async fn wait_for_boot_backfill(data_dir: &Path) {
    let state = data_dir.join("backfill-state");
    let in_flight = || {
        std::fs::read_dir(&state).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().ends_with(".inflight"))
        })
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
    while in_flight() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn repair_backfill_timestamps() {
    let fixture = Fixture::json(
        "/admin/repair-session-times",
        json!({"dry_run": true,
        "repaired": [{"session_id": TEXT, "old_started_at_us": 0, "new_started_at_us": 1}],
        "skipped": [{"session_id": "session", "reason": TEXT}]}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let sessions = root
        .path()
        .join(".claude/projects")
        .join(cwd.to_string_lossy().replace('/', "-"));
    std::fs::create_dir_all(&sessions).unwrap();
    let header = json!({"sessionId": ID, "cwd": cwd});
    let event = json!({"type": "user", "message": {"role": "user", "content": "hello"},
        "timestamp": "2020-01-01T00:00:00Z"});
    std::fs::write(
        sessions.join("session.jsonl"),
        format!("{header}\n{event}\n"),
    )
    .unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &[
                "repair-backfill-timestamps",
                "--workspace",
                "ws",
                "--project",
                "proj",
            ],
        )
        .await,
        true,
        2,
    );
}

#[rstest::rstest]
#[case::session("session_wrong_bucket", 6)]
#[case::collision("project_name_collision", 6)]
#[tokio::test]
async fn audit_known_findings(#[case] check: &str, #[case] replacements: usize) {
    let fixture = Fixture::json(
        "/admin/audit-contamination",
        json!({"findings": [{
        "check": check, "confidence": TEXT, "entity_kind": "session", "entity_id": TEXT,
        "landed_workspace": TEXT, "landed_project": TEXT, "expected_project": TEXT,
        "cwd": TEXT, "collision_kind": TEXT, "peer_projects": TEXT}]}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(root.path(), &fixture.url, &["audit-contamination"]).await,
        true,
        replacements,
    );
}

#[rstest::rstest]
#[case::default("", None, "--from-workspace default")]
#[case::marker(r#"workspace = "team space""#, None, "--from-workspace 'team space'")]
#[case::leading_dash(r#"workspace = "-team""#, None, "--from-workspace=-team")]
#[case::explicit(r#"workspace = "other""#, Some("chosen"), "--from-workspace chosen")]
#[tokio::test]
async fn move_session_confirmation_keeps_the_resolved_source_workspace(
    #[case] marker: &str,
    #[case] explicit: Option<&str>,
    #[case] source: &str,
) {
    let fixture = Fixture::json("/admin/move-session", json!({"sessions": []})).await;
    let root = tempfile::tempdir().unwrap();
    git2::Repository::init(root.path()).unwrap();
    std::fs::write(root.path().join(".ai-memory.toml"), marker).unwrap();
    let mut args = vec![
        "move-session",
        "--from-project",
        "scratch",
        "--to",
        "target",
    ];
    if let Some(workspace) = explicit {
        args.extend(["--from-workspace", workspace]);
    }
    let output = cli(root.path(), &fixture.url, &args).await;
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!(
            "ai-memory move-session --from-project scratch {source} --to target --confirm"
        )),
        "{stdout}"
    );
}

#[tokio::test]
async fn move_session_batch() {
    let fixture = Fixture::json(
        "/admin/move-session",
        json!({"from": {"workspace": TEXT, "project": TEXT},
        "to": {"workspace": TEXT, "project": TEXT}, "total": 1, "moved": 1,
        "sessions": [{"session_id": TEXT, "page": TEXT, "cwd": TEXT}],
        "pre_checkpoint": TEXT, "checkpoint": TEXT}),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    assert_human(
        &cli(
            root.path(),
            &fixture.url,
            &[
                "move-session",
                "--from-workspace",
                "ws",
                "--from-project",
                "proj",
                "--to",
                "other",
            ],
        )
        .await,
        true,
        9,
    );
}

/// A marker ships with the repository, so the workspace and project names it
/// declares are foreign text too: the scope note every marker-scoped command
/// prints (`resolve_scope`) and the workspace-only note (`resolve_workspace`)
/// must print them inert. Both notes come before any request, so a dead
/// server is enough.
#[tokio::test]
async fn marker_scope_names_are_inert() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("work").join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(
        repo.join(".ai-memory.toml"),
        "workspace = \"ws\u{1b}]0;owned\u{7}\u{202e}evil\"\nproject = \"proj\u{1b}[31mred\"\n",
    )
    .unwrap();
    let dead = ai_memory_test_support::dead_http_endpoint();
    let id = "00000000-0000-4000-8000-000000000000";
    for args in [
        &["search", "foo"][..],
        &["recent"],
        &["repair-split", "--project-id", id, "--from-project-id", id],
    ] {
        let mut cmd = command(root.path(), &dead, args);
        cmd.current_dir(&repo);
        let output = tokio::time::timeout(Duration::from_secs(30), cmd.output())
            .await
            .expect("CLI exceeded the fixture deadline")
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        for text in [&stdout, &stderr] {
            assert!(
                !text.contains(['\u{1b}', '\u{7}', '\u{202e}']),
                "`{}` printed a raw control: {text:?}",
                args.join(" ")
            );
        }
        assert!(
            stderr.contains("evil"),
            "`{}` announced the marker scope: {stderr}",
            args.join(" ")
        );
    }
}
