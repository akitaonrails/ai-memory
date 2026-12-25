//! `ai-memory session-event` — archive/restore lifecycle bridge for
//! integrations such as the Zeron archive UI.
//!
//! Unlike `ai-memory hook`, this posts one event through `/hook/batch` so the
//! server processes it inline and the caller learns the terminal outcome. It
//! bypasses harness capture policy and handoff delivery: an archive is an
//! explicit lifecycle action, and a restore must reopen an existing session
//! without claiming a baton or creating a session ai-memory never saw.

use std::path::Path;

use ai_memory_core::AgentKind;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::cli::SessionEventArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, http_client};

#[derive(Debug, Serialize)]
struct HookBody<'a> {
    session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct HookBatchItem<'a> {
    url: String,
    body: HookBody<'a>,
}

#[derive(Debug, Deserialize)]
struct HookBatchAck {
    accepted: usize,
    results: Option<Vec<HookBatchResult>>,
}

#[derive(Debug, Deserialize)]
struct HookBatchResult {
    index: usize,
    outcome: String,
}

/// Run the `session-event` subcommand.
///
/// # Errors
/// Returns an error when the agent is unknown, the checkout's server profile
/// is refused, or the server rejects/drops the lifecycle event.
pub async fn run(config: &Config, args: SessionEventArgs) -> Result<()> {
    let agent = AgentKind::from_wire(&args.agent);
    if agent == AgentKind::Other && !args.agent.eq_ignore_ascii_case("other") {
        bail!("unknown agent: {}", args.agent);
    }
    let restore = args.action == "restore";
    let cwd = args
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let endpoint = match cwd {
        Some(cwd) => ServerEndpoint::for_checkout_at(config, Path::new(cwd)).await?,
        None => ServerEndpoint::for_checkout(config).await?,
    };
    let event = if restore {
        "session-start"
    } else {
        "session-end"
    };
    let hook_url = hook_url(&endpoint, event, agent, cwd, restore)?;
    let item = HookBatchItem {
        url: hook_url,
        body: HookBody {
            session_id: &args.session_id,
            cwd,
            source: restore.then_some("resume"),
        },
    };
    let batch_url = endpoint.build_url("/hook/batch");
    let request = http_client().post(&batch_url).json(&[item]);
    let request = endpoint.authenticate(request);
    let response = request
        .send()
        .await
        .with_context(|| format!("posting session-event to {batch_url}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let detail: String = body.trim().chars().take(400).collect();
        bail!("server returned {status}: {detail}");
    }
    let ack: HookBatchAck = response
        .json()
        .await
        .with_context(|| format!("parsing hook batch ack from {batch_url}"))?;
    if ack.accepted != 1 {
        bail!(
            "server accepted {} of 1 session-event deliveries",
            ack.accepted
        );
    }
    let outcome = ack.results.and_then(|results| {
        let [HookBatchResult { index: 0, outcome }] = results.as_slice() else {
            return None;
        };
        Some(outcome.clone())
    });
    if let Some(outcome) = outcome.as_deref()
        && !matches!(outcome, "stored" | "replayed" | "resumed" | "ignored_end")
    {
        bail!("server refused the session-event ({outcome})");
    }
    if args.json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "action": args.action,
                "agent": agent.as_str(),
                "session_id": args.session_id,
                "outcome": outcome,
            })
        );
    } else {
        println!(
            "session-event: {} {} {} -> {}",
            args.action,
            agent.as_str(),
            args.session_id,
            outcome.as_deref().unwrap_or("accepted")
        );
    }
    Ok(())
}

fn hook_url(
    endpoint: &ServerEndpoint,
    event: &str,
    agent: AgentKind,
    cwd: Option<&str>,
    restore: bool,
) -> Result<String> {
    let mut url = reqwest::Url::parse(&endpoint.build_url("/hook"))
        .context("building session-event hook URL")?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("event", event)
            .append_pair("agent", agent.as_str());
        if let Some(cwd) = cwd {
            pairs.append_pair("cwd", cwd);
        }
        if restore {
            pairs.append_pair("reopen_only", "1");
        }
    }
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_url_marks_reopen_only_and_archive_does_not() {
        let endpoint = ServerEndpoint::from_pair(Some("http://127.0.0.1:49374".into()), None);
        let archive = hook_url(
            &endpoint,
            "session-end",
            AgentKind::Codex,
            Some(r"D:\repo"),
            false,
        )
        .unwrap();
        assert!(archive.contains("event=session-end"));
        assert!(archive.contains("agent=codex"));
        assert!(!archive.contains("reopen_only"));
        let restore =
            hook_url(&endpoint, "session-start", AgentKind::KimiCode, None, true).unwrap();
        assert!(restore.contains("event=session-start"));
        assert!(restore.contains("agent=kimi-code"));
        assert!(restore.contains("reopen_only=1"));
    }
}
