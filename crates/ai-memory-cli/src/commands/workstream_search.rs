//! Explicit retrieval for history older than a managed startup packet.

use ai_memory_core::{NativeSessionIdentity, Sanitizer, WorkstreamEvent};
use anyhow::Result;

use super::show::{terminal_body, terminal_text};
use crate::cli::WorkstreamSearchArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, get_json};

/// Search or tail one portable managed-workstream ledger.
pub async fn run(config: &Config, args: WorkstreamSearchArgs) -> Result<()> {
    if args.before_sequence.is_some() && !args.query.trim().is_empty() {
        anyhow::bail!("before_sequence cannot be combined with a text query");
    }
    let i18n = &config.i18n;
    let endpoint = ServerEndpoint::for_checkout(config).await?;
    let path = format!("/workstream/{}/events", args.workstream_id);
    let limit = args.limit.to_string();
    let before = args.before_sequence.map(|cursor| cursor.to_string());
    let mut query: Vec<(&str, &str)> = vec![("q", args.query.as_str()), ("limit", limit.as_str())];
    if let Some(before) = &before {
        query.push(("before_sequence", before.as_str()));
    }
    let mut events: Vec<WorkstreamEvent> = get_json(&endpoint, &path, &query).await?;
    // Older servers ignore the cursor and return the newest page again.
    // Printing it would make a caller paging by the last sequence loop.
    if let Some(cursor) = args.before_sequence
        && events.iter().any(|event| event.sequence >= cursor)
    {
        anyhow::bail!("{}", i18n.text("cli-workstream-search-ignored-cursor"));
    }
    let sanitizer = Sanitizer::new(&config.sanitize)?;
    for event in &mut events {
        event.native_session_id =
            NativeSessionIdentity::project(&event.native_session_id, &sanitizer);
    }
    if args.json {
        let json = serde_json::to_string_pretty(&events)?;
        crate::terminal::write_stdout(format_args!("{json}\n"))?;
        return Ok(());
    }
    if events.is_empty() {
        crate::terminal::write_stdout(format_args!(
            "{}\n",
            i18n.text("cli-workstream-search-no-matching-managed-workstream-events")
        ))?;
        return Ok(());
    }
    for event in events {
        let role = event.display_label();
        crate::terminal::write_stdout(format_args!(
            "{}\n",
            crate::localization::format(
                i18n,
                "cli-workstream-search-event",
                &[
                    ("value0", format!("{}", event.sequence)),
                    ("value1", event.agent.as_str().to_string()),
                    ("value2", terminal_text(role))
                ]
            )
        ))?;
        if let Some(source) = &event.source_record_id {
            crate::terminal::write_stdout(format_args!(
                "{}\n",
                crate::localization::format(
                    i18n,
                    "cli-workstream-search-source-record",
                    &[("value0", serde_json::to_string(source)?.to_string())]
                )
            ))?;
        }
        if !event.metadata.is_null() {
            crate::terminal::write_stdout(format_args!(
                "{}\n",
                crate::localization::format(
                    i18n,
                    "cli-workstream-search-provenance",
                    &[(
                        "value0",
                        serde_json::to_string(&event.metadata)?.to_string()
                    )]
                )
            ))?;
        }
        crate::terminal::write_stdout(format_args!("{}\n\n", terminal_body(&event.content)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ai_memory_core::WorkstreamId;

    use super::*;

    #[tokio::test]
    async fn workstream_search_rejects_before_sequence_with_query_before_endpoint_lookup() {
        let config = Config {
            server_url: "://unconfigured".into(),
            ..Default::default()
        };
        let args = WorkstreamSearchArgs {
            workstream_id: WorkstreamId::new(),
            query: "migration".into(),
            limit: 20,
            before_sequence: Some(10),
            json: false,
        };
        let err = run(&config, args)
            .await
            .expect_err("combining before_sequence and a non-blank query must fail locally");
        assert!(
            err.to_string()
                .contains("before_sequence cannot be combined with a text query"),
            "unexpected error: {err:#}"
        );
    }
}
