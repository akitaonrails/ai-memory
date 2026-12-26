//! `ai-memory redact` — thin HTTP client that previews where a credential is
//! stored, via `POST /admin/redact/preview`. Writes nothing.

use std::io::{IsTerminal, Read};

use ai_memory_core::SecretNeedle;
use ai_memory_store::RedactionFindings;
use anyhow::{Context, Result};
use serde::Serialize;

use super::show::terminal_text;
use crate::cli::RedactArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, post_json};
use crate::terminal::outln;

/// Request body. No `Debug`: it may hold the leaked value.
#[derive(Serialize)]
struct PreviewRequest {
    rescrub: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
}

/// Run the `redact` subcommand.
///
/// # Errors
/// Returns an error if stdin cannot be read, the server is unreachable or it
/// refuses the request.
pub async fn run(config: &Config, args: RedactArgs) -> Result<()> {
    let value = args
        .value_stdin
        .then(|| value_from_stdin(config))
        .transpose()?;
    let endpoint = ServerEndpoint::from_config_resolving_auth(config).await;
    let findings: RedactionFindings = post_json(
        &endpoint,
        "/admin/redact/preview",
        &PreviewRequest {
            rescrub: args.rescrub,
            value,
        },
    )
    .await?;

    if args.json {
        outln!("{}", serde_json::to_string_pretty(&findings)?)?;
        return Ok(());
    }
    render(config, &findings)?;
    Ok(())
}

fn value_from_stdin(config: &Config) -> Result<String> {
    let i18n = &config.i18n;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprintln!("{}", i18n.text("cli-redact-paste-the-value-then-end-input"));
    }
    read_value(stdin.lock()).context(i18n.text("cli-redact-reading-the-value-from-stdin"))
}

/// The value on `input`, without the one line ending a pipe adds. Reads just
/// past the server's limit so an oversized input is refused, not truncated.
fn read_value(input: impl Read) -> std::io::Result<String> {
    // Room for a `\r\n` and one byte that marks the input as too long.
    const SLACK_BYTES: usize = 3;
    let mut value = String::new();
    input
        .take((SecretNeedle::MAX_BYTES + SLACK_BYTES) as u64)
        .read_to_string(&mut value)?;
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    Ok(value)
}

fn render(config: &Config, findings: &RedactionFindings) -> std::io::Result<()> {
    let i18n = &config.i18n;
    outln!("{}", i18n.text("cli-redact-preview-nothing-was-changed"))?;
    render_rows(config, findings)?;
    render_locations(config, findings)?;
    if findings.reviewed_pages_skipped > 0 {
        outln!(
            "\n{}",
            i18n.format(
                "cli-redact-skipped-reviewed-pages",
                &[("value0", findings.reviewed_pages_skipped.to_string())]
            )
        )?;
    }
    outln!("\n{}", i18n.text("cli-redact-not-checked"))?;
    outln!("{}", i18n.text("cli-redact-rotate-the-credential"))?;
    Ok(())
}

fn render_rows(config: &Config, findings: &RedactionFindings) -> std::io::Result<()> {
    let i18n = &config.i18n;
    if findings.tables.is_empty() {
        return outln!("{}", i18n.text("cli-redact-no-stored-row-matches"));
    }
    outln!("\n{}", i18n.text("cli-redact-matching-rows"))?;
    for (table, rows) in &findings.tables {
        outln!("  {}: {rows}", terminal_text(table))?;
    }
    Ok(())
}

fn render_locations(config: &Config, findings: &RedactionFindings) -> std::io::Result<()> {
    let i18n = &config.i18n;
    if !findings.sessions.is_empty() {
        outln!("\n{}", i18n.text("cli-redact-sessions"))?;
        for session in &findings.sessions {
            outln!("  {}", terminal_text(session))?;
        }
    }
    if !findings.pages.is_empty() {
        outln!("\n{}", i18n.text("cli-redact-pages"))?;
        for page in &findings.pages {
            outln!(
                "  {}/{}: {}",
                terminal_text(&page.workspace),
                terminal_text(&page.project),
                terminal_text(&page.path)
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_value_drops_one_line_ending_and_keeps_the_rest() {
        for (input, value) in [
            ("hunter2", "hunter2"),
            ("hunter2\n", "hunter2"),
            ("hunter2\r\n", "hunter2"),
            ("hunter2\n\n", "hunter2\n"),
            (" spaced \n", " spaced "),
        ] {
            assert_eq!(read_value(input.as_bytes()).unwrap(), value, "{input:?}");
        }
    }

    #[test]
    fn read_value_does_not_truncate_an_oversized_input_to_the_limit() {
        let input = "a".repeat(SecretNeedle::MAX_BYTES * 2);
        assert!(read_value(input.as_bytes()).unwrap().len() > SecretNeedle::MAX_BYTES);
    }
}
