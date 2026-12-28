//! `ai-memory pending-writes` — review staged auto-improvement proposals.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::show::{terminal_body, terminal_text};
use crate::cli::{
    PendingWriteIdArgs, PendingWriteRejectArgs, PendingWritesArgs, PendingWritesCommand,
    PendingWritesListArgs,
};
use crate::config::Config;
use crate::http_client::{ServerEndpoint, get_json, post_json_with_query};
use crate::terminal::{out, outln};

#[derive(Debug, Deserialize, Serialize)]
struct ProposalSummary {
    id: String,
    status: String,
    operation: String,
    target_path: String,
    kind: String,
    title: String,
    confidence: f64,
}

#[derive(Debug, Deserialize, Serialize)]
struct ProposalDetail {
    summary: ProposalSummary,
    rationale: String,
    body_markdown: String,
    events: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize, Serialize)]
struct DiffResponse {
    diff: String,
}

/// The `/admin/pending-writes` path for `id`. The id is one URL segment, so
/// it is percent-encoded: an unencoded `/`, `?` or `#` in an operator-supplied
/// id must not change the path or the query.
fn proposal_path(id: &str, suffix: &str) -> String {
    format!(
        "/admin/pending-writes/{}{suffix}",
        super::user::url_encode(id)
    )
}

pub async fn run(config: &Config, args: PendingWritesArgs) -> Result<()> {
    let ep = ServerEndpoint::for_checkout(config).await?;
    match args.command {
        PendingWritesCommand::List(args) => list(config, &ep, args).await,
        PendingWritesCommand::Show(args) => show(config, &ep, args).await,
        PendingWritesCommand::Diff(args) => diff(config, &ep, args).await,
        PendingWritesCommand::Approve(args) => approve(config, &ep, args).await,
        PendingWritesCommand::Reject(args) => reject(config, &ep, args).await,
    }
}

async fn list(config: &Config, ep: &ServerEndpoint, args: PendingWritesListArgs) -> Result<()> {
    let i18n = &config.i18n;
    let (workspace, project) =
        super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
    let limit = args.limit.to_string();
    let mut query = vec![
        ("workspace", workspace.as_str()),
        ("project", project.as_str()),
        ("limit", limit.as_str()),
    ];
    if let Some(status) = args.status.as_deref() {
        query.push(("status", status));
    }
    let proposals: Vec<ProposalSummary> = get_json(ep, "/admin/pending-writes", &query).await?;
    if args.json {
        outln!("{}", serde_json::to_string_pretty(&proposals)?)?;
    } else if proposals.is_empty() {
        outln!(
            "{}",
            i18n.format(
                "cli-pending-writes-no-pending-writes",
                &[
                    ("value0", terminal_text(&workspace)),
                    ("value1", terminal_text(&project))
                ]
            )
        )?;
    } else {
        for p in proposals {
            outln!(
                "{}  {}  {}  {}",
                terminal_text(&p.id),
                terminal_text(&p.status),
                terminal_text(&p.operation),
                terminal_text(&p.target_path)
            )?;
        }
    }
    Ok(())
}

async fn show(config: &Config, ep: &ServerEndpoint, args: PendingWriteIdArgs) -> Result<()> {
    let i18n = &config.i18n;
    let (workspace, project) =
        super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
    let detail: ProposalDetail = get_json(
        ep,
        &proposal_path(&args.id, ""),
        &[
            ("workspace", workspace.as_str()),
            ("project", project.as_str()),
        ],
    )
    .await?;
    if args.json {
        outln!("{}", serde_json::to_string_pretty(&detail)?)?;
    } else {
        outln!(
            "{} [{}] {}",
            terminal_text(&detail.summary.target_path),
            terminal_text(&detail.summary.status),
            terminal_text(&detail.summary.title)
        )?;
        outln!(
            "{}",
            i18n.format(
                "cli-pending-writes-body",
                &[
                    ("value0", terminal_body(&detail.rationale)),
                    ("value1", terminal_body(&detail.body_markdown))
                ]
            )
        )?;
    }
    Ok(())
}

async fn diff(config: &Config, ep: &ServerEndpoint, args: PendingWriteIdArgs) -> Result<()> {
    let (workspace, project) =
        super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
    let resp: DiffResponse = get_json(
        ep,
        &proposal_path(&args.id, "/diff"),
        &[
            ("workspace", workspace.as_str()),
            ("project", project.as_str()),
        ],
    )
    .await?;
    if args.json {
        outln!("{}", serde_json::to_string_pretty(&resp)?)?;
    } else {
        out!("{}", terminal_body(&resp.diff))?;
    }
    Ok(())
}

async fn approve(config: &Config, ep: &ServerEndpoint, args: PendingWriteIdArgs) -> Result<()> {
    let i18n = &config.i18n;
    let (workspace, project) =
        super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
    let resp: serde_json::Value = post_json_with_query(
        ep,
        &proposal_path(&args.id, "/approve"),
        &[
            ("workspace", workspace.as_str()),
            ("project", project.as_str()),
        ],
        &serde_json::json!({}),
    )
    .await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!(
            "{}",
            i18n.format(
                "cli-pending-writes-approved",
                &[("value0", args.id.to_string())]
            )
        );
    }
    Ok(())
}

async fn reject(config: &Config, ep: &ServerEndpoint, args: PendingWriteRejectArgs) -> Result<()> {
    let i18n = &config.i18n;
    let (workspace, project) =
        super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
    let resp: serde_json::Value = post_json_with_query(
        ep,
        &proposal_path(&args.id, "/reject"),
        &[
            ("workspace", workspace.as_str()),
            ("project", project.as_str()),
        ],
        &serde_json::json!({ "reason": args.reason }),
    )
    .await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!(
            "{}",
            i18n.format(
                "cli-pending-writes-rejected",
                &[("value0", args.id.to_string())]
            )
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::proposal_path;

    #[test]
    fn proposal_ids_are_one_encoded_path_segment() {
        assert_eq!(proposal_path("pw-123", ""), "/admin/pending-writes/pw-123");
        assert_eq!(
            proposal_path("pw-123", "/diff"),
            "/admin/pending-writes/pw-123/diff"
        );
        assert_eq!(
            proposal_path("../users?x=1#f", "/approve"),
            "/admin/pending-writes/..%2Fusers%3Fx%3D1%23f/approve"
        );
        assert_eq!(
            proposal_path("a/b", "/reject"),
            "/admin/pending-writes/a%2Fb/reject"
        );
    }
}
