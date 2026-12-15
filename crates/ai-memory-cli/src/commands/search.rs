//! `ai-memory search` — run an FTS5 query against the wiki index.
//!
//! Thin HTTP client. Calls `GET /admin/search?q=…&limit=…`; renders
//! the hits as human text or JSON. Never opens the store directly.
//!
//! The scope comes from the cwd (or `--workspace`/`--project`) unless
//! `--global` is passed: then no scope is sent, the server searches every
//! project's wiki pages, and each hit carries its `workspace`/`project`.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::show::{terminal_body, terminal_text};
use crate::cli::SearchArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, get_json};

/// FTS5 hit, mirrors the `/admin/search` fields used here.
#[derive(Debug, Deserialize, Serialize)]
struct Hit {
    /// Set only on a global search: the workspace the page lives in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    /// Set only on a global search: the project the page lives in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    path: String,
    title: String,
    snippet: String,
    rank: f64,
}

/// Run the `search` subcommand.
///
/// # Errors
/// Returns an error if the server is unreachable or returns non-2xx.
pub async fn run(config: &Config, args: SearchArgs) -> Result<()> {
    let ep = ServerEndpoint::for_checkout(config).await?;
    let limit_str = args.limit.to_string();
    let mut query = vec![("q", args.query.clone()), ("limit", limit_str)];
    if !args.global {
        let (workspace, project) =
            super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
        query.push(("workspace", workspace));
        query.push(("project", project));
    }
    let query: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let hits: Vec<Hit> = get_json(&ep, "/admin/search", &query).await?;

    if args.json {
        let json = serde_json::to_string_pretty(&hits)?;
        crate::terminal::write_stdout(format_args!("{json}\n"))?;
    } else {
        let text = render_text(&config.i18n, &args.query, &hits);
        crate::terminal::write_stdout(format_args!("{text}"))?;
    }
    Ok(())
}

fn render_text(i18n: &ai_memory_core::i18n::Localizer, query: &str, hits: &[Hit]) -> String {
    use std::fmt::Write as _;
    if hits.is_empty() {
        return i18n.format(
            "cli-search-no-results-for-query",
            &[("value0", format!("{:?}", query))],
        );
    }
    let mut out = i18n.format(
        "cli-search-result-s-for-query",
        &[
            ("value0", format!("{}", hits.len())),
            ("value1", format!("{:?}", query)),
        ],
    );
    for hit in hits {
        let _ = match (&hit.workspace, &hit.project) {
            (Some(workspace), Some(project)) => writeln!(
                out,
                "{}",
                i18n.format(
                    "cli-search-scoped-hit",
                    &[
                        ("value0", terminal_text(workspace)),
                        ("value1", terminal_text(project)),
                        ("value2", terminal_text(&hit.path)),
                        ("value3", format!("{:.4}", hit.rank))
                    ]
                )
            ),
            _ => writeln!(
                out,
                "{}",
                i18n.format(
                    "cli-search-hit",
                    &[
                        ("value0", terminal_text(&hit.path)),
                        ("value1", format!("{:.4}", hit.rank))
                    ]
                )
            ),
        };
        let _ = writeln!(out, "    {}", terminal_text(&hit.title));
        let _ = writeln!(out, "    {}", terminal_body(&snippet_text(&hit.snippet)));
    }
    out
}

/// `/admin/search` returns each snippet as the HTML that
/// `ai_memory_store::highlighted_snippet_html` builds: page text escaped and
/// matches wrapped in `<mark>`. The terminal shows the page text instead.
/// Page text cannot carry a raw `<mark>`, since the server escapes it, and
/// `&amp;` is decoded last so an escaped entity in the page stays literal.
fn snippet_text(html: &str) -> String {
    html.replace("<mark>", "")
        .replace("</mark>", "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(json: serde_json::Value) -> Hit {
        serde_json::from_value(json).expect("hit deserializes")
    }

    #[test]
    fn global_hits_render_with_their_project() {
        let hits = vec![
            hit(serde_json::json!({
                "id": "ignored", "workspace": "acme", "project": "api",
                "path": "notes/wal.md", "title": "WAL", "snippet": "wal mode", "rank": -1.5
            })),
            hit(serde_json::json!({
                "workspace": "default", "project": "web",
                "path": "notes/wal.md", "title": "WAL too", "snippet": "also wal", "rank": -1.0
            })),
        ];
        let text = render_text(&ai_memory_core::i18n::Localizer::default(), "wal", &hits);
        assert!(
            text.contains("  acme/api  notes/wal.md  rank=-1.5000\n"),
            "{text}"
        );
        assert!(
            text.contains("  default/web  notes/wal.md  rank=-1.0000\n"),
            "{text}"
        );

        let json = serde_json::to_value(&hits).unwrap();
        assert_eq!(json[0]["workspace"], "acme");
        assert_eq!(json[0]["project"], "api");
        assert_eq!(json[1]["project"], "web");
    }

    #[test]
    fn snippets_render_as_the_page_text_not_html() {
        let start = ai_memory_store::FTS_HIGHLIGHT_START;
        let end = ai_memory_store::FTS_HIGHLIGHT_END;
        let raw = format!(
            "Don't pipe a <b> tag & {start}zephyrine{end} into \"sh\"; \
             <mark>literal</mark> and &lt;already escaped&gt; stay as written."
        );
        let html = ai_memory_store::highlighted_snippet_html(&raw);
        assert_eq!(snippet_text(&html), ai_memory_store::plain_snippet(&raw));

        let hits = vec![hit(serde_json::json!({
            "path": "notes/quoting.md", "title": "Quoting",
            "snippet": html, "rank": -1.5
        }))];
        let text = render_text(
            &ai_memory_core::i18n::Localizer::default(),
            "zephyrine",
            &hits,
        );
        assert!(
            text.contains(
                "    Don't pipe a <b> tag & zephyrine into \"sh\"; \
                 <mark>literal</mark> and &lt;already escaped&gt; stay as written.\n"
            ),
            "{text}"
        );
        let json = serde_json::to_value(&hits).unwrap();
        assert_eq!(json[0]["snippet"], html, "--json keeps the server's HTML");
    }

    #[test]
    fn scoped_hits_render_and_serialize_as_before() {
        let hits = vec![hit(serde_json::json!({
            "id": "ignored", "path": "notes/wal.md", "title": "WAL",
            "snippet": "wal mode", "rank": -1.5
        }))];
        let text = render_text(&ai_memory_core::i18n::Localizer::default(), "wal", &hits);
        assert!(text.contains("  notes/wal.md  rank=-1.5000\n"), "{text}");
        let json = serde_json::to_value(&hits).unwrap();
        assert!(json[0].get("workspace").is_none());
        assert!(json[0].get("project").is_none());
        assert_eq!(
            render_text(&ai_memory_core::i18n::Localizer::default(), "wal", &[]),
            "no results for \"wal\"\n"
        );
    }
}
