//! `ai-memory check-diff` — match changed git files against memory pages that
//! reference them in `source_files`.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;

use ai_memory_consolidate::{RepoDiffError, changed_files_in_repo};
use ai_memory_core::Tier;
use ai_memory_core::i18n::Localizer;
use ai_memory_store::PageWithSourceFiles;
use anyhow::{Context, Result, anyhow};
use serde::Serialize;

use super::show::terminal_text;
use crate::cli::CheckDiffArgs;
use crate::config::Config;
use crate::http_client::{ServerEndpoint, get_json, is_missing_route};
use crate::terminal::{out, outln};

const SOURCE_FILES_PATH: &str = "/api/v1/source-files";

/// JSON output for `ai-memory check-diff --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct CheckDiffOutput {
    changed_files: Vec<String>,
    matches: Vec<CheckDiffMatch>,
}

/// One memory page whose `source_files` intersect the repository diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct CheckDiffMatch {
    path: String,
    title: String,
    tier: Tier,
    kind: Option<String>,
    matched_source_files: Vec<String>,
}

fn match_priority(m: &CheckDiffMatch) -> u8 {
    if m.path.starts_with("_rules/") || m.kind.as_deref() == Some("rule") {
        0
    } else if m.path.starts_with("decisions/") || m.kind.as_deref() == Some("decision") {
        1
    } else if m.path.starts_with("gotchas/") || m.kind.as_deref() == Some("gotcha") {
        2
    } else {
        3
    }
}

fn map_repo_diff_error(i18n: &Localizer, err: RepoDiffError) -> anyhow::Error {
    match err {
        RepoDiffError::NotAGitRepository(dir) => anyhow!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-check-diff-not-a-git-repository",
                &[("value0", format!("{}", dir.display()))]
            )
        ),
        RepoDiffError::InvalidRevision { rev, detail } => anyhow!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-check-diff-invalid-git-revision",
                &[("value0", rev), ("value1", detail)]
            )
        ),
        RepoDiffError::Git(git_err) => anyhow::Error::from(git_err),
    }
}

/// Run the `check-diff` subcommand.
///
/// # Errors
/// Returns an error if the directory is not a git repository, `--base` cannot
/// be resolved, scope resolution fails, or the server returns a non-2xx error.
pub async fn run(config: &Config, args: CheckDiffArgs) -> Result<()> {
    let i18n = &config.i18n;
    super::refuse_empty_explicit(args.workspace.as_deref(), "--workspace")?;
    super::refuse_empty_explicit(args.project.as_deref(), "--project")?;
    super::refuse_empty_explicit(args.base.as_deref(), "--base")?;

    let (repo_dir, endpoint, workspace, project) = if let Some(repo_dir) = args.repo {
        let endpoint = ServerEndpoint::for_checkout_at(config, &repo_dir).await?;
        let (workspace, project) = super::resolve_scope_for_path_with_explicit(
            config,
            &repo_dir,
            args.workspace.as_deref(),
            args.project.as_deref(),
        )?;
        (repo_dir, endpoint, workspace, project)
    } else {
        let cwd = std::env::current_dir().context("resolving the current working directory")?;
        let endpoint = ServerEndpoint::for_checkout(config).await?;
        let (workspace, project) =
            super::resolve_scope(config, args.workspace.as_deref(), args.project.as_deref())?;
        (cwd, endpoint, workspace, project)
    };

    let changed_files = changed_files_in_repo(&repo_dir, args.base.as_deref())
        .map_err(|err| map_repo_diff_error(i18n, err))?;

    let pages: Vec<PageWithSourceFiles> = match get_json(
        &endpoint,
        SOURCE_FILES_PATH,
        &[
            ("workspace", workspace.as_str()),
            ("project", project.as_str()),
        ],
    )
    .await
    {
        Ok(pages) => pages,
        Err(err) if is_missing_route(&err) => {
            return Err(err.context(i18n.text("cli-check-diff-source-files-route-missing")));
        }
        Err(err) => return Err(err),
    };

    let changed_set: HashSet<&str> = changed_files.iter().map(String::as_str).collect();
    let mut matches: Vec<CheckDiffMatch> = pages
        .into_iter()
        .filter_map(|page| {
            let matched: BTreeSet<String> = page
                .source_files
                .into_iter()
                .map(|sf| sf.path)
                .filter(|path| changed_set.contains(path.as_str()))
                .collect();
            if matched.is_empty() {
                None
            } else {
                Some(CheckDiffMatch {
                    path: page.path,
                    title: page.title,
                    tier: page.tier,
                    kind: page.kind,
                    matched_source_files: matched.into_iter().collect(),
                })
            }
        })
        .collect();

    matches.sort_by(|a, b| {
        match_priority(a)
            .cmp(&match_priority(b))
            .then_with(|| a.path.cmp(&b.path))
    });

    let output = CheckDiffOutput {
        changed_files,
        matches,
    };

    if args.json {
        outln!("{}", serde_json::to_string_pretty(&output)?)?;
    } else {
        out!("{}", render_human(i18n, &output))?;
    }
    Ok(())
}

fn tier_name(tier: Tier) -> &'static str {
    match tier {
        Tier::Working => "working",
        Tier::Episodic => "episodic",
        Tier::Semantic => "semantic",
        Tier::Procedural => "procedural",
    }
}

fn render_human(i18n: &Localizer, output: &CheckDiffOutput) -> String {
    if output.changed_files.is_empty() {
        let mut line = i18n.text("cli-check-diff-no-changed-files");
        line.push('\n');
        return line;
    }
    if output.matches.is_empty() {
        let mut line = crate::localization::format(
            i18n,
            "cli-check-diff-no-matches",
            &[("value0", output.changed_files.len().to_string())],
        );
        line.push('\n');
        return line;
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}",
        crate::localization::format(
            i18n,
            "cli-check-diff-matches-header",
            &[
                ("value0", output.matches.len().to_string()),
                ("value1", output.changed_files.len().to_string()),
            ],
        )
    );
    for m in &output.matches {
        let badge = match m.kind.as_deref() {
            Some(kind) => format!("{} · {}", tier_name(m.tier), terminal_text(kind)),
            None => tier_name(m.tier).to_owned(),
        };
        let _ = writeln!(out, "  {}  [{badge}]", terminal_text(&m.path));
        if !m.title.is_empty() {
            let _ = writeln!(out, "    {}", terminal_text(&m.title));
        }
        let files_joined = m
            .matched_source_files
            .iter()
            .map(|p| terminal_text(p))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "    {}",
            crate::localization::format(
                i18n,
                "cli-check-diff-matched-files",
                &[("value0", files_joined)]
            )
        );
    }
    out
}
