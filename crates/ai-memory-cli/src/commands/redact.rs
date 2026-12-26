//! `ai-memory redact --rescrub` — thin HTTP client for `POST /admin/redact`
//! (#3279): re-apply the server's current sanitizer to text already stored.
//!
//! A preview unless `--confirm` is passed. The server's report carries
//! counts, kinds and locations, never the matched text, so printing it is
//! safe; every server-supplied value still goes through the terminal
//! neutralizer.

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
    confirm: bool,
    dry_run: bool,
}

fn request(args: &RedactArgs) -> Result<RedactRequest<'_>> {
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
        confirm: args.confirm,
        dry_run: !args.confirm,
    })
}

/// Run the `redact` subcommand.
///
/// # Errors
/// Returns an error for a partial or empty scope, an unreachable server, or a
/// non-2xx response (a refused scope, a non-root caller on a multi-user
/// server).
pub async fn run(config: &Config, args: RedactArgs) -> Result<()> {
    let i18n = &config.i18n;
    let body = request(&args)?;
    let endpoint = ServerEndpoint::from_config_resolving_auth(config).await;
    let report: serde_json::Value = post_json(&endpoint, "/admin/redact", &body).await?;

    if args.json {
        outln!("{}", serde_json::to_string_pretty(&report)?)?;
        return Ok(());
    }

    let dry_run = report["dry_run"].as_bool().unwrap_or(true);
    let n = |v: &serde_json::Value, key: &str| v[key].as_u64().unwrap_or(0);
    let s = |v: &serde_json::Value, key: &str| v[key].as_str().unwrap_or("?").to_string();
    let empty = Vec::new();
    let tables = report["tables"].as_array().unwrap_or(&empty);
    let total: u64 = tables.iter().map(|t| n(t, "rows_redacted")).sum();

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
    } else if total > 0 {
        outln!("{}", i18n.text("cli-redact-to-apply"))?;
        outln!("  {}", apply_command(&args))?;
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
    if total > 0 {
        outln!("{}", i18n.text("cli-redact-rotate"))?;
    }
    Ok(())
}

/// The command that applies this preview. `--allow-text` values are left out
/// on purpose: they would be echoed back into the terminal and its
/// scrollback, and the operator already has them.
fn apply_command(args: &RedactArgs) -> String {
    let mut cmd = String::from("ai-memory redact --rescrub --confirm");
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
            confirm,
            json: false,
        }
    }

    #[test]
    fn a_partial_or_empty_scope_is_refused_before_any_request() {
        assert!(request(&args(Some("default"), None, false)).is_err());
        assert!(request(&args(None, Some("app"), false)).is_err());
        assert!(request(&args(Some("default"), Some(" "), false)).is_err());
        // Controls.
        assert!(request(&args(None, None, false)).is_ok());
        assert!(request(&args(Some("default"), Some("app"), false)).is_ok());
    }

    #[test]
    fn without_confirm_the_request_is_a_dry_run() {
        let preview = serde_json::to_value(request(&args(None, None, false)).unwrap()).unwrap();
        assert_eq!(
            preview,
            serde_json::json!({ "mode": "rescrub", "confirm": false, "dry_run": true })
        );
        let apply = serde_json::to_value(request(&args(None, None, true)).unwrap()).unwrap();
        assert_eq!(apply["dry_run"], false);
        assert_eq!(apply["confirm"], true);
    }
}
