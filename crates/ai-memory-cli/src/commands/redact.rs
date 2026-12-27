//! `ai-memory redact --rescrub` — thin HTTP client for `POST /admin/redact`
//! (#3279): re-apply the server's current sanitizer to text already stored.
//!
//! A preview unless `--confirm` is passed. The server's report carries
//! counts, kinds and locations, never the matched text, so printing it is
//! safe; every server-supplied value still goes through the terminal
//! neutralizer. `--value-stdin` reads one exact value from a pipe and sends
//! it in the request body only: never argv, never printed, never logged.
//!
//! Exit status: 0 when nothing this server can see still holds a match, 3
//! when a copy may remain (the report's `incomplete` codes), 1 on an error.

use std::io::{IsTerminal as _, Read as _};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::cli::RedactArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, post_json};
use crate::localization::format;
use crate::terminal::outln;

/// Request sent to `POST /admin/redact`.
#[derive(Serialize)]
struct RedactRequest<'a> {
    mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<&'a str>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    allow_text: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    confirm: bool,
    dry_run: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    compact: bool,
}

/// Exit status when a copy may remain: see the module docs.
pub const EXIT_INCOMPLETE: i32 = 3;

/// The longest value read from standard input; the server refuses anything
/// past its own limit, and this keeps a stray pipe from filling memory.
const MAX_STDIN_BYTES: u64 = ai_memory_core::MAX_LITERAL_BYTES as u64 + 2;

/// The value piped to `--value-stdin`, without the one line break a shell
/// or a password manager adds. Nothing else is trimmed: the server refuses
/// surrounding whitespace instead of guessing.
fn read_value(input: impl std::io::Read) -> Result<String> {
    let mut bytes = Vec::new();
    input.take(MAX_STDIN_BYTES).read_to_end(&mut bytes)?;
    let mut value = String::from_utf8(bytes)?;
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    Ok(value)
}

fn request(args: &RedactArgs, value: Option<String>) -> Result<RedactRequest<'_>> {
    super::refuse_empty_explicit(args.workspace.as_deref(), "--workspace")?;
    super::refuse_empty_explicit(args.project.as_deref(), "--project")?;
    if args.workspace.is_some() != args.project.is_some() {
        bail!("--workspace and --project must be provided together");
    }
    Ok(RedactRequest {
        mode: "rescrub",
        workspace: args.workspace.as_deref(),
        project: args.project.as_deref(),
        allow_text: &args.allow_text,
        value,
        confirm: args.confirm,
        dry_run: !args.confirm,
        compact: args.compact,
    })
}

/// Run the `redact` subcommand and return its exit status.
///
/// # Errors
/// Returns an error for a partial or empty scope, a terminal or unreadable
/// `--value-stdin`, an unreachable server, or a non-2xx response (a refused
/// scope or value, a non-root caller).
pub async fn run(config: &Config, args: RedactArgs) -> Result<i32> {
    let i18n = &config.i18n;
    let value = if args.value_stdin {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            bail!(i18n.text("cli-redact-value-terminal"));
        }
        // The read error is not shown: it could quote what was read.
        Some(
            read_value(stdin.lock())
                .map_err(|_| anyhow::anyhow!(i18n.text("cli-redact-value-unreadable")))?,
        )
    } else {
        None
    };
    let body = request(&args, value)?;
    let endpoint = ServerEndpoint::from_config_resolving_auth(config).await;
    let report: serde_json::Value = post_json(&endpoint, "/admin/redact", &body).await?;
    drop(body);
    let status = if report["complete"].as_bool().unwrap_or(false) {
        0
    } else {
        EXIT_INCOMPLETE
    };

    if args.json {
        outln!("{}", serde_json::to_string_pretty(&report)?)?;
        return Ok(status);
    }

    let dry_run = report["dry_run"].as_bool().unwrap_or(true);
    let n = |v: &serde_json::Value, key: &str| v[key].as_u64().unwrap_or(0);
    let s = |v: &serde_json::Value, key: &str| v[key].as_str().unwrap_or("?").to_string();
    let empty = Vec::new();
    let tables = report["tables"].as_array().unwrap_or(&empty);
    let files = report["files"].as_array().unwrap_or(&empty);
    let total: u64 = tables.iter().map(|t| n(t, "rows_redacted")).sum::<u64>() + files.len() as u64;

    if total == 0 {
        outln!("{}", i18n.text("cli-redact-nothing"))?;
    } else {
        outln!(
            "{}",
            i18n.text(if dry_run {
                "cli-redact-preview-heading"
            } else {
                "cli-redact-applied-heading"
            })
        )?;
        for t in tables.iter().filter(|t| n(t, "rows_redacted") > 0) {
            outln!(
                "{}",
                format(
                    i18n,
                    "cli-redact-table-line",
                    &[
                        ("table", s(t, "table")),
                        ("rows", n(t, "rows_redacted").to_string()),
                        ("redactions", n(t, "redactions").to_string()),
                        ("scanned", n(t, "rows_scanned").to_string()),
                    ],
                )
            )?;
        }
        let kinds: Vec<String> = report["kinds"]
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .map(|k| format!("{} ×{}", s(k, "kind"), n(k, "count")))
            .collect();
        outln!(
            "{}",
            format(i18n, "cli-redact-kinds", &[("kinds", kinds.join(", "))])
        )?;
        outln!("{}", i18n.text("cli-redact-locations-heading"))?;
        for l in report["locations"].as_array().unwrap_or(&empty) {
            outln!(
                "{}",
                format(
                    i18n,
                    "cli-redact-location",
                    &[
                        ("table", s(l, "table")),
                        ("workspace", s(l, "workspace")),
                        ("project", s(l, "project")),
                        ("record", s(l, "record")),
                        ("redactions", n(l, "redactions").to_string()),
                    ],
                )
            )?;
        }
        if report["locations_truncated"].as_bool().unwrap_or(false) {
            outln!("{}", i18n.text("cli-redact-locations-truncated"))?;
        }
        if !files.is_empty() {
            outln!("{}", i18n.text("cli-redact-files-heading"))?;
        }
        for f in files {
            outln!(
                "{}",
                format(
                    i18n,
                    "cli-redact-file",
                    &[
                        ("kind", s(f, "kind")),
                        ("workspace", s(f, "workspace")),
                        ("project", s(f, "project")),
                        ("path", s(f, "path")),
                        ("lines", n(f, "lines").to_string()),
                    ],
                )
            )?;
        }
        if report["files_truncated"].as_bool().unwrap_or(false) {
            outln!("{}", i18n.text("cli-redact-list-truncated"))?;
        }
    }

    if !dry_run {
        let rewritten = n(&report, "pages_rewritten");
        if rewritten > 0 {
            outln!(
                "{}",
                i18n.format(
                    "cli-redact-pages-rewritten",
                    &[("count", rewritten.to_string())]
                )
            )?;
        }
        for f in report["page_failures"].as_array().unwrap_or(&empty) {
            outln!(
                "{}",
                format(
                    i18n,
                    "cli-redact-page-failure",
                    &[
                        ("workspace", s(f, "workspace")),
                        ("project", s(f, "project")),
                        ("path", s(f, "path")),
                        ("reason", s(f, "reason")),
                    ],
                )
            )?;
        }
        if report["page_failures_truncated"].as_bool().unwrap_or(false) {
            outln!("{}", i18n.text("cli-redact-list-truncated"))?;
        }
        let remaining = &report["remaining"];
        if n(remaining, "rows") + n(remaining, "pages") + n(remaining, "files") > 0 {
            outln!(
                "{}",
                i18n.format(
                    "cli-redact-remaining",
                    &[
                        ("rows", n(remaining, "rows").to_string()),
                        ("pages", n(remaining, "pages").to_string()),
                        ("files", n(remaining, "files").to_string()),
                    ]
                )
            )?;
        }
        if report["compaction"].is_object() {
            outln!(
                "{}",
                i18n.format(
                    "cli-redact-compacted",
                    &[(
                        "bytes",
                        n(&report["compaction"], "bytes_reclaimed").to_string()
                    )]
                )
            )?;
        }
    } else if total > 0 {
        outln!("{}", i18n.text("cli-redact-to-apply"))?;
        outln!("  {}", apply_command(&args))?;
    }

    for u in report["files_unreadable"].as_array().unwrap_or(&empty) {
        outln!(
            "{}",
            format(
                i18n,
                "cli-redact-file-unreadable",
                &[
                    ("kind", s(u, "kind")),
                    ("workspace", s(u, "workspace")),
                    ("project", s(u, "project")),
                ],
            )
        )?;
    }

    let names = report["names"].as_array().unwrap_or(&empty);
    if !names.is_empty() {
        outln!("{}", i18n.text("cli-redact-names-heading"))?;
        for name in names {
            outln!(
                "{}",
                format(
                    i18n,
                    "cli-redact-name-item",
                    &[
                        ("table", s(name, "table")),
                        ("column", s(name, "column")),
                        ("rows", n(name, "rows").to_string()),
                    ],
                )
            )?;
        }
    }

    let uncovered = report["uncovered"].as_array().unwrap_or(&empty);
    if !uncovered.is_empty() {
        outln!("{}", i18n.text("cli-redact-uncovered-heading"))?;
        for u in uncovered {
            outln!(
                "{}",
                format(
                    i18n,
                    "cli-redact-uncovered-item",
                    &[("store", s(u, "store")), ("path", s(u, "path"))],
                )
            )?;
        }
        if report["uncovered_truncated"].as_bool().unwrap_or(false) {
            outln!("{}", i18n.text("cli-redact-uncovered-truncated"))?;
        }
    }

    outln!("{}", i18n.text("cli-redact-not-covered-heading"))?;
    for item in report["not_covered"].as_array().unwrap_or(&empty) {
        outln!(
            "{}",
            format(
                i18n,
                "cli-redact-not-covered-item",
                &[("item", item.as_str().unwrap_or("?").to_string())]
            )
        )?;
    }
    if status == 0 {
        outln!("{}", i18n.text("cli-redact-complete"))?;
    } else {
        outln!("{}", i18n.text("cli-redact-incomplete-heading"))?;
        for reason in report["incomplete"].as_array().unwrap_or(&empty) {
            let code = reason.as_str().unwrap_or_default();
            let Some(key) = reason_key(code) else {
                // A newer server's code: show it as sent.
                outln!(
                    "{}",
                    format(
                        i18n,
                        "cli-redact-not-covered-item",
                        &[("item", code.to_string())]
                    )
                )?;
                continue;
            };
            outln!("{}", i18n.text(key))?;
        }
    }
    if total > 0 || status != 0 {
        outln!("{}", i18n.text("cli-redact-rotate"))?;
    }
    Ok(status)
}

/// The catalog line for one `incomplete` code of the report, or `None` for
/// a code this client does not know.
fn reason_key(code: &str) -> Option<&'static str> {
    Some(match code {
        "matches_found" => "cli-redact-reason-matches-found",
        "matches_remain" => "cli-redact-reason-matches-remain",
        "files_unreadable" => "cli-redact-reason-files-unreadable",
        "names_match" => "cli-redact-reason-names-match",
        "git_history" => "cli-redact-reason-git-history",
        "git_history_unscanned" => "cli-redact-reason-git-history-unscanned",
        "raw_segments" => "cli-redact-reason-raw-segments",
        "free_pages" => "cli-redact-reason-free-pages",
        "wal_busy" => "cli-redact-reason-wal-busy",
        _ => return None,
    })
}

/// The command that applies this preview, compaction included: without it the
/// old bytes stay in the database file. `--allow-text` values are left out
/// on purpose: they would be echoed back into the terminal and its
/// scrollback, and the operator already has them.
fn apply_command(args: &RedactArgs) -> String {
    let mut cmd = String::from("ai-memory redact --rescrub --confirm --compact");
    if let (Some(ws), Some(proj)) = (&args.workspace, &args.project) {
        cmd.push_str(&format!(
            " --workspace {} --project {}",
            crate::commands::show::terminal_text(ws),
            crate::commands::show::terminal_text(proj)
        ));
    }
    if !args.allow_text.is_empty() {
        cmd.push_str(" --allow-text …");
    }
    if args.value_stdin {
        cmd.push_str(" --value-stdin");
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(workspace: Option<&str>, project: Option<&str>, confirm: bool) -> RedactArgs {
        RedactArgs {
            rescrub: true,
            workspace: workspace.map(str::to_string),
            project: project.map(str::to_string),
            allow_text: Vec::new(),
            value_stdin: false,
            confirm,
            compact: false,
            json: false,
        }
    }

    fn request_(args: &RedactArgs) -> Result<RedactRequest<'_>> {
        request(args, None)
    }

    #[test]
    fn a_partial_or_empty_scope_is_refused_before_any_request() {
        assert!(request_(&args(Some("default"), None, false)).is_err());
        assert!(request_(&args(None, Some("app"), false)).is_err());
        assert!(request_(&args(Some("default"), Some(" "), false)).is_err());
        // Controls.
        assert!(request_(&args(None, None, false)).is_ok());
        assert!(request_(&args(Some("default"), Some("app"), false)).is_ok());
    }

    #[test]
    fn without_confirm_the_request_is_a_dry_run() {
        let preview = serde_json::to_value(request_(&args(None, None, false)).unwrap()).unwrap();
        assert_eq!(
            preview,
            serde_json::json!({ "mode": "rescrub", "confirm": false, "dry_run": true })
        );
        let apply = serde_json::to_value(request_(&args(None, None, true)).unwrap()).unwrap();
        assert_eq!(apply["dry_run"], false);
        assert_eq!(apply["confirm"], true);
    }

    #[test]
    fn the_value_loses_only_the_line_break_a_pipe_adds_and_rides_in_the_body() {
        for (input, want) in [
            ("hunter2-value\n", "hunter2-value"),
            ("hunter2-value\r\n", "hunter2-value"),
            ("hunter2-value", "hunter2-value"),
            (" spaced-value \n", " spaced-value "),
            ("two\n\n", "two\n"),
        ] {
            assert_eq!(read_value(input.as_bytes()).unwrap(), want, "{input:?}");
        }
        let long = "x".repeat(10_000);
        assert_eq!(
            read_value(long.as_bytes()).unwrap().len() as u64,
            MAX_STDIN_BYTES,
            "a stray pipe is cut, and the server refuses the rest"
        );
        let a = args(None, None, false);
        let body =
            serde_json::to_value(request(&a, Some("hunter2-value".into())).unwrap()).unwrap();
        assert_eq!(body["value"], "hunter2-value");
        let mut with_flag = args(None, None, false);
        with_flag.value_stdin = true;
        assert!(!apply_command(&with_flag).contains("hunter2"));
        assert!(apply_command(&with_flag).ends_with("--value-stdin"));
    }

    /// Every code the server sends has its own catalog line: an
    /// unmapped one would print as a bare code, and `files_unreadable` is
    /// the one that says a project's files were never checked.
    #[test]
    fn every_incomplete_code_has_a_catalog_line() {
        let english = ai_memory_core::i18n::Localizer::new(ai_memory_core::i18n::Language::English);
        for code in [
            "matches_found",
            "matches_remain",
            "files_unreadable",
            "names_match",
            "git_history",
            "git_history_unscanned",
            "raw_segments",
            "free_pages",
            "wal_busy",
        ] {
            let key = reason_key(code).unwrap_or_else(|| panic!("{code} unmapped"));
            // The other catalogs are held to the same keys by the core
            // crate's catalog-parity test.
            assert_ne!(english.text(key), key, "{code}: {key} missing");
        }
        assert_eq!(reason_key("some_future_code"), None);
    }
}
