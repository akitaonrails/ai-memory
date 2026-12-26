//! `ai-memory read-page` — display the full body of a wiki page.
//!
//! Two resolution modes:
//! - `--path <path>`: fetch the page at that exact wiki path.
//! - positional `<query>`: FTS5 search scoped to the current project;
//!   fetches the top-ranking hit's full body.
//!
//! The project is auto-detected from the current directory (same heuristic
//! as `search`). Pass `--project` to target a different project explicitly.
//!
//! Thin HTTP client. Never opens the store or wiki directly.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::show::{terminal_body, terminal_text};
use crate::cli::ReadPageArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, get_json};

/// Mirrors the `ReadPageResponse` struct on the server side.
#[derive(Debug, Deserialize, Serialize)]
struct PageContent {
    path: String,
    #[serde(default)]
    workspace: String,
    #[serde(default)]
    project: String,
    title: Option<String>,
    body: String,
    frontmatter: serde_json::Value,
    /// The server marks reads from the index when the Markdown file is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    served_from: Option<String>,
    /// Set by the server when the page's `expires_at` TTL has passed: the
    /// exact-path read still answers, while `search` no longer lists the page.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    expired: bool,
}

/// Run the `read-page` subcommand.
///
/// # Errors
/// Returns an error if an explicit scope flag or `--path` is empty, the query
/// is empty without `--path`, neither `--path` nor a query is supplied, or the
/// server is unreachable or returns non-2xx.
pub async fn run(config: &Config, args: ReadPageArgs) -> Result<()> {
    let i18n = &config.i18n;
    super::refuse_empty_explicit(args.workspace.as_deref(), "--workspace")?;
    super::refuse_empty_explicit(args.project.as_deref(), "--project")?;
    let path = match args.path.as_deref() {
        Some(p) if p.trim().is_empty() => {
            bail!(
                "{}",
                i18n.text("cli-read-page-path-was-passed-empty-specify-the-wiki-page-path-to-read")
            );
        }
        Some(p) => Some(p),
        None => None,
    };
    let query = match args.query.as_deref() {
        Some(q) if path.is_none() && q.trim().is_empty() => {
            bail!(
                "{}",
                i18n.text(
                    "cli-read-page-search-query-was-passed-empty-specify-a-query-or-path-wiki-path"
                )
            );
        }
        Some(q) => Some(q),
        None => None,
    };
    if path.is_none() && query.is_none() {
        bail!(
            "{}",
            i18n.text("cli-read-page-provide-a-query-positional-or-path-wiki-path")
        );
    }

    let (workspace, project) =
        super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
    let ep = ServerEndpoint::for_checkout(config).await?;

    let page: PageContent = if let Some(raw_path) = path {
        get_json(
            &ep,
            "/admin/read-page",
            &[
                ("workspace", workspace.as_str()),
                ("project", project.as_str()),
                ("path", raw_path),
            ],
        )
        .await?
    } else if let Some(q) = query {
        get_json(
            &ep,
            "/admin/read-page",
            &[
                ("workspace", workspace.as_str()),
                ("project", project.as_str()),
                ("q", q),
            ],
        )
        .await?
    } else {
        unreachable!();
    };

    if args.json {
        let json = serde_json::to_string_pretty(&page)?;
        crate::terminal::write_stdout(format_args!("{json}\n"))?;
    } else {
        let text = render_text(&config.i18n, &page);
        crate::terminal::write_stdout(format_args!("{text}"))?;
    }
    Ok(())
}

fn render_text(i18n: &ai_memory_core::i18n::Localizer, page: &PageContent) -> String {
    let mut out = String::new();
    if let Some(title) = &page.title {
        out.push_str(&format!("# {}\n", terminal_text(title)));
    }
    out.push_str(&i18n.format(
        "cli-read-page-path",
        &[("value0", terminal_text(&page.path))],
    ));
    if let Some(source) = &page.served_from {
        out.push_str(&i18n.format("cli-read-page-source", &[("value0", terminal_text(source))]));
    }
    if page.expired {
        out.push_str(&i18n.text("cli-read-page-expired-true"));
    }
    out.push('\n');
    out.push_str(&terminal_body(&page.body));
    if !page.body.ends_with('\n') {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(expired: bool) -> PageContent {
        PageContent {
            path: "notes/example.md".into(),
            workspace: "default".into(),
            project: "app".into(),
            title: Some("Example".into()),
            body: "body".into(),
            frontmatter: serde_json::json!({}),
            served_from: None,
            expired,
        }
    }

    #[test]
    fn text_output_marks_only_expired_pages() {
        assert_eq!(
            render_text(&ai_memory_core::i18n::Localizer::default(), &page(false)),
            "# Example\npath: notes/example.md\n\nbody\n"
        );
        assert_eq!(
            render_text(&ai_memory_core::i18n::Localizer::default(), &page(true)),
            "# Example\npath: notes/example.md\nexpired: true\n\nbody\n"
        );
    }

    #[test]
    fn database_fallback_survives_json_and_text_output() {
        use ai_memory_core::i18n::{Language, Localizer};

        let mut response = serde_json::to_value(page(true)).unwrap();
        response["served_from"] = serde_json::json!("db-fallback");
        let parsed: PageContent = serde_json::from_value(response.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), response);
        let en = render_text(&Localizer::default(), &parsed);
        assert!(
            en.contains("source: db-fallback\nexpired: true\n\nbody\n"),
            "{en}"
        );
        let pt = render_text(&Localizer::new(Language::PortugueseBrazil), &parsed);
        assert!(pt.contains("origem: db-fallback\n"), "{pt}");
    }

    #[test]
    fn older_server_response_defaults_to_live() {
        let parsed: PageContent = serde_json::from_value(serde_json::json!({
            "path": "notes/example.md",
            "title": null,
            "body": "body\n",
            "frontmatter": {}
        }))
        .unwrap();
        assert!(!parsed.expired);
        assert!(
            serde_json::to_value(parsed)
                .unwrap()
                .get("served_from")
                .is_none()
        );
    }

    fn args(
        path: Option<&str>,
        query: Option<&str>,
        workspace: Option<&str>,
        project: Option<&str>,
    ) -> ReadPageArgs {
        ReadPageArgs {
            query: query.map(Into::into),
            path: path.map(Into::into),
            workspace: workspace.map(Into::into),
            project: project.map(Into::into),
            json: false,
        }
    }

    #[tokio::test]
    async fn an_empty_workspace_is_refused_before_scope_or_network_work() {
        for empty in ["", " \t "] {
            let error = run(
                &Config::default(),
                args(Some("notes/example.md"), None, Some(empty), None),
            )
            .await
            .unwrap_err();
            assert!(
                error.to_string().contains("--workspace was passed empty"),
                "unexpected error: {error}"
            );
        }
    }

    #[tokio::test]
    async fn an_empty_project_is_refused_before_scope_or_network_work() {
        for empty in ["", " \t "] {
            let error = run(
                &Config::default(),
                args(Some("notes/example.md"), None, None, Some(empty)),
            )
            .await
            .unwrap_err();
            assert!(
                error.to_string().contains("--project was passed empty"),
                "unexpected error: {error}"
            );
        }
    }

    #[tokio::test]
    async fn an_empty_path_is_refused_before_scope_or_network_work() {
        for empty in ["", " \t "] {
            let error = run(&Config::default(), args(Some(empty), None, None, None))
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("--path was passed empty"),
                "unexpected error: {error}"
            );
        }
    }

    #[tokio::test]
    async fn an_empty_query_is_refused_before_scope_or_network_work() {
        for empty in ["", " \t "] {
            let error = run(&Config::default(), args(None, Some(empty), None, None))
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("search query was passed empty"),
                "unexpected error: {error}"
            );
        }
    }

    #[tokio::test]
    async fn missing_both_path_and_query_is_refused_before_scope_or_network_work() {
        let error = run(&Config::default(), args(None, None, None, None))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("provide a query (positional) or --path <wiki-path>"),
            "unexpected error: {error}"
        );
    }
}
