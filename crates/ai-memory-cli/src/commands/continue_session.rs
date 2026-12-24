//! `ai-memory continue` — resume the most recent managed checkout globally.
//!
//! `run`'s bare mode already continues the current checkout's newest usable
//! session, but its workstream lookup is keyed by `(workspace, project,
//! repo fingerprint, worktree fingerprint)`, so the caller must already be
//! inside the project. This command supplies the missing step: it picks the
//! checkout from the client-local registry, then hands the same bare-mode
//! launch the directory to run in.
//!
//! Ordering comes from `ProjectLink::linked_at`, which every successful
//! managed prepare refreshes. No server round-trip decides the checkout: the
//! server never exposes host filesystem paths, and a stale or retargeted
//! link must be rejected on this host anyway.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::cli::{ContinueArgs, RunArgs};
use crate::commands::project_registry::{self, ProjectLink};
use crate::commands::show::{terminal_text, validate_registered_path};
use crate::config::Config;
use crate::http_client::ServerEndpoint;

/// Resolve the newest still-valid checkout and continue it.
pub async fn run(config: &Config, args: ContinueArgs) -> Result<i32> {
    let i18n = &config.i18n;
    let endpoint = ServerEndpoint::for_checkout(config).await?;
    let links = project_registry::links_for_server(config, &endpoint)?;
    let candidates = filter_workspace(links, args.workspace.as_deref());
    if candidates.is_empty() {
        bail!(
            "{}", i18n.text("cli-continue-session-no-managed-checkout-is-linked-for-this-server-yet-launch-one-with-ai-memory"));
    }

    let (candidates, invalid_timestamps) = newest_first(candidates);
    let mut rejected = invalid_timestamps.len();
    for link in invalid_timestamps {
        eprintln!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-continue-session-skipping-client-registry-has-an-invalid-linked-at-timestamp",
                &[("value0", scope_label(&link).to_string())]
            )
        );
    }
    for link in candidates {
        let target = match resolve_target(config, &link) {
            Ok(target) => target,
            Err(reason) => {
                // Never fall through to an older checkout silently: the user
                // asked for "where I was", and landing somewhere else without
                // saying so would attach this session to the wrong project.
                // The reason quotes the registry's own path, so it is
                // stripped like every other stored string before it reaches
                // the terminal.
                let label = scope_label(&link);
                eprintln!(
                    "{}",
                    crate::localization::format(
                        i18n,
                        "cli-continue-session-skipping-label",
                        &[
                            ("value0", label.to_string()),
                            ("value1", terminal_text(&reason.to_string()).to_string())
                        ]
                    )
                );
                rejected += 1;
                continue;
            }
        };
        eprintln!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-continue-session-continuing-in",
                &[
                    ("value0", scope_label(&link).to_string()),
                    (
                        "value1",
                        terminal_text(&target.to_string_lossy()).to_string()
                    )
                ]
            )
        );
        let endpoint = endpoint_for_link(config, &link, &target).await?;
        let project_id = project_registry::project_binding(
            config,
            &endpoint,
            &link.workspace,
            &link.project,
            &target,
        )?
        .map(|scope| scope.project_id);
        let project = launch_project(config, &target, &link.project, project_id)?;
        return crate::commands::run::run_from(
            config,
            RunArgs {
                workspace: Some(link.workspace),
                project: Some(project),
                project_id,
                workstream: None,
                new_workstream: None,
                or_new: false,
                executable: None,
                yolo: args.yolo,
                true_yolo: args.true_yolo,
                jail: None,
                no_jail: false,
                jail_map: Vec::new(),
                jail_rw_map: Vec::new(),
                fresh: args.fresh,
                force_unlock: false,
                no_autowire: false,
                no_exit_prompt: false,
                require_server: false,
                profile: None,
                env: Vec::new(),
                env_file: None,
                // Bare mode: `run` resolves the harness that owns the newest
                // usable session for this workstream.
                harness: None,
                claude_wrapper: None,
                native_args: Vec::new(),
            },
            &target,
        )
        .await;
    }

    bail!(
        "{}",
        crate::localization::format(
            i18n,
            "cli-continue-session-no-linked-checkout-is-still-usable-skipped-pick-one-explicitly-with-ai-memor",
            &[("value0", format!("{}", rejected))]
        )
    )
}

fn filter_workspace(links: Vec<ProjectLink>, workspace: Option<&str>) -> Vec<ProjectLink> {
    match workspace {
        Some(name) => links.into_iter().filter(|l| l.workspace == name).collect(),
        None => links,
    }
}

/// Order links newest-first.
///
/// Corrupt timestamps are returned separately and are never launch candidates.
/// One bad row must not strand valid checkouts. Ties break on `(workspace,
/// project)` so the choice is deterministic.
fn newest_first(links: Vec<ProjectLink>) -> (Vec<ProjectLink>, Vec<ProjectLink>) {
    let mut valid = Vec::with_capacity(links.len());
    let mut invalid = Vec::new();
    for link in links {
        match linked_at(&link) {
            Some(timestamp) => valid.push((timestamp, link)),
            None => invalid.push(link),
        }
    }
    valid.sort_by(|(a_timestamp, a_link), (b_timestamp, b_link)| {
        b_timestamp
            .cmp(a_timestamp)
            .then_with(|| a_link.workspace.cmp(&b_link.workspace))
            .then_with(|| a_link.project.cmp(&b_link.project))
    });
    (valid.into_iter().map(|(_, link)| link).collect(), invalid)
}

fn linked_at(link: &ProjectLink) -> Option<jiff::Timestamp> {
    link.linked_at.parse().ok()
}

/// A registry entry and its workstream belong to one server. Recheck the
/// selected checkout before reusing that server's project id or run name.
pub(super) async fn endpoint_for_link(
    config: &Config,
    link: &ProjectLink,
    target: &std::path::Path,
) -> Result<ServerEndpoint> {
    let endpoint = ServerEndpoint::for_checkout_at(config, target).await?;
    if endpoint.identity() != link.server {
        bail!(
            "this checkout now selects a different server; run `ai-memory run` there to link it before resuming"
        );
    }
    Ok(endpoint)
}

/// Revalidate a stored checkout before launching anything inside it.
///
/// Both checks matter. The path check rejects a directory that moved or was
/// replaced by a symlink; the scope check rejects a directory that still
/// exists but now resolves to a different project, which would otherwise
/// file this session's memory under the wrong scope.
pub(super) fn resolve_target(config: &Config, link: &ProjectLink) -> Result<PathBuf> {
    let i18n = &config.i18n;
    let path = validate_registered_path(&link.path)?;
    let (workspace, project) = super::resolve_scope_for_path(config, &path)?;
    if workspace != link.workspace || project != link.project {
        let bound = project_registry::project_binding_for_server(
            config,
            &link.server,
            &workspace,
            &project,
            &path,
        )?;
        if bound
            .is_some_and(|scope| scope.workspace == link.workspace && scope.project == link.project)
        {
            return Ok(path);
        }
        bail!(
            "{}",
            crate::localization::format(
                i18n,
                "cli-continue-session-checkout-now-resolves-to",
                &[
                    ("value0", terminal_text(&workspace).to_string()),
                    ("value1", terminal_text(&project).to_string())
                ]
            )
        );
    }
    Ok(path)
}

/// The project name to pass `run` for a listed checkout. With a bound ID,
/// `run` saves the name as the binding's requested project, so it must be the
/// name the checkout derives itself, not one derived from the caller's
/// directory. After `rename-project` the two differ (#3239).
pub(super) fn launch_project(
    config: &Config,
    target: &Path,
    listed_project: &str,
    project_id: Option<ai_memory_core::ProjectId>,
) -> Result<String> {
    match project_id {
        Some(_) => Ok(super::resolve_scope_for_path(config, target)?.1),
        None => Ok(listed_project.to_owned()),
    }
}

fn scope_label(link: &ProjectLink) -> String {
    terminal_text(&format!("{}/{}", link.workspace, link.project))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(workspace: &str, project: &str, linked_at: &str) -> ProjectLink {
        ProjectLink {
            server: "http://127.0.0.1:49374".to_owned(),
            workspace: workspace.to_owned(),
            project: project.to_owned(),
            path: PathBuf::from("/checkout").join(project),
            linked_at: linked_at.to_owned(),
        }
    }

    fn projects(links: &[ProjectLink]) -> Vec<&str> {
        links.iter().map(|l| l.project.as_str()).collect()
    }

    #[test]
    fn newest_linked_checkout_wins() {
        let (ordered, invalid) = newest_first(vec![
            link("default", "older", "2026-07-01T10:00:00Z"),
            link("default", "newest", "2026-08-01T09:00:00Z"),
            link("default", "middle", "2026-07-20T23:59:59Z"),
        ]);
        assert!(invalid.is_empty());
        assert_eq!(projects(&ordered), ["newest", "middle", "older"]);
    }

    /// Timestamps are compared as instants, not strings: an offset spelling
    /// that sorts earlier lexically can still be the newer instant.
    #[test]
    fn ordering_compares_instants_not_raw_strings() {
        let (ordered, invalid) = newest_first(vec![
            link("default", "utc", "2026-08-01T09:00:00Z"),
            link("default", "offset", "2026-08-01T11:30:00+02:00"),
        ]);
        assert!(invalid.is_empty());
        assert_eq!(projects(&ordered), ["offset", "utc"]);
    }

    /// One corrupt row must not strand every other checkout.
    #[test]
    fn unparsable_timestamps_are_rejected_without_stranding_valid_links() {
        let (ordered, invalid) = newest_first(vec![
            link("default", "corrupt", "not-a-timestamp"),
            link("default", "valid", "2026-01-01T00:00:00Z"),
        ]);
        assert_eq!(projects(&ordered), ["valid"]);
        assert_eq!(projects(&invalid), ["corrupt"]);
    }

    #[test]
    fn equal_timestamps_break_ties_deterministically() {
        let same = "2026-08-01T09:00:00Z";
        let (first, first_invalid) = newest_first(vec![
            link("b-workspace", "zeta", same),
            link("a-workspace", "alpha", same),
        ]);
        let (second, second_invalid) = newest_first(vec![
            link("a-workspace", "alpha", same),
            link("b-workspace", "zeta", same),
        ]);
        assert!(first_invalid.is_empty());
        assert!(second_invalid.is_empty());
        assert_eq!(projects(&first), ["alpha", "zeta"]);
        assert_eq!(projects(&first), projects(&second));
    }

    #[test]
    fn empty_registry_orders_to_nothing() {
        let (ordered, invalid) = newest_first(Vec::new());
        assert!(ordered.is_empty());
        assert!(invalid.is_empty());
    }

    fn config_at(path: &std::path::Path) -> Config {
        Config {
            data_dir: path.to_path_buf(),
            ..Config::default()
        }
    }

    fn make_project(root: &std::path::Path, name: &str) -> PathBuf {
        let path = root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("Cargo.toml"), b"").unwrap();
        path.canonicalize().unwrap()
    }

    fn link_to(path: PathBuf, workspace: &str, project: &str) -> ProjectLink {
        ProjectLink {
            server: "http://127.0.0.1:49374".to_owned(),
            workspace: workspace.to_owned(),
            project: project.to_owned(),
            path,
            linked_at: "2026-08-01T09:00:00Z".to_owned(),
        }
    }

    #[tokio::test]
    async fn a_retargeted_checkout_cannot_reuse_another_servers_link() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project = make_project(tmp.path(), "app");
        let mut config = config_at(&tmp.path().join("data"));
        config.auth.bearer_token = Some("INSTALL-TOKEN".into());
        let mut link = link_to(project.clone(), "default", "app");
        assert!(endpoint_for_link(&config, &link, &project).await.is_ok());

        crate::server_profiles::add(
            &config.data_dir,
            &crate::server_profiles::ProfileName::parse("selected").unwrap(),
            "http://127.0.0.1:49375/memory",
            &[project.to_string_lossy().into_owned()],
            Some("PROFILE-TOKEN"),
        )
        .unwrap();
        std::fs::write(project.join(".ai-memory.toml"), "server = \"selected\"\n").unwrap();
        let error = endpoint_for_link(&config, &link, &project)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("different server"), "{error}");
        assert!(!error.contains("TOKEN"), "{error}");

        link.server = "http://127.0.0.1:49375/memory".into();
        let endpoint = endpoint_for_link(&config, &link, &project).await.unwrap();
        assert_eq!(endpoint.auth_token.as_deref(), Some("PROFILE-TOKEN"));
        link.server = "http://127.0.0.1:49375/another-mount".into();
        assert!(endpoint_for_link(&config, &link, &project).await.is_err());
    }

    #[test]
    fn a_checkout_whose_scope_still_matches_resolves() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project = make_project(tmp.path(), "app");
        let link = link_to(project.clone(), "default", "app");

        assert_eq!(
            resolve_target(&config_at(tmp.path()), &link).unwrap(),
            project
        );
    }

    /// `run` saves the name passed with an ID as the binding's requested
    /// project. A renamed checkout must pass its marker's name, not the
    /// renamed one or a name derived from the caller's directory (#3239).
    #[test]
    fn a_launch_by_id_passes_the_name_the_checkout_derives() {
        let tmp = tempfile::TempDir::new().unwrap();
        let checkout = make_project(tmp.path(), "app");
        std::fs::write(checkout.join(".ai-memory.toml"), b"project = \"old\"\n").unwrap();
        let config = config_at(tmp.path());
        let id = Some(ai_memory_core::ProjectId::new());

        assert_eq!(
            launch_project(&config, &checkout, "renamed", id).unwrap(),
            "old"
        );
        assert_eq!(
            launch_project(&config, &checkout, "renamed", None).unwrap(),
            "renamed"
        );
    }

    /// A checkout that was deleted (or renamed) must not resume: the launch
    /// would otherwise start in whatever now occupies the path.
    #[test]
    fn a_missing_checkout_is_rejected() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project = make_project(tmp.path(), "app");
        let link = link_to(project.clone(), "default", "app");
        std::fs::remove_dir_all(&project).unwrap();

        assert!(resolve_target(&config_at(tmp.path()), &link).is_err());
    }

    /// The link's recorded scope is authoritative. If the directory now
    /// resolves elsewhere, resuming would file this session's memory under
    /// the wrong project.
    #[test]
    fn a_checkout_that_changed_scope_is_rejected() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project = make_project(tmp.path(), "app");
        let link = link_to(project, "default", "was-named-differently");

        let error = resolve_target(&config_at(tmp.path()), &link).unwrap_err();
        assert!(
            error.to_string().contains("now resolves to"),
            "unexpected error: {error}"
        );
    }

    /// Registry strings reach the terminal on the skip path, so an escape
    /// sequence stored in a checkout path must not be replayed.
    #[test]
    fn skip_reasons_are_stripped_before_reaching_the_terminal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let link = link_to(
            PathBuf::from("/missing\u{1b}[31m/checkout"),
            "default",
            "app",
        );

        let reason = resolve_target(&config_at(tmp.path()), &link).unwrap_err();
        let rendered = terminal_text(&reason.to_string());
        assert!(!rendered.contains('\u{1b}'), "escape survived: {rendered}");
    }

    /// A recorded directory replaced by a symlink pointing somewhere else
    /// must not be followed.
    #[cfg(unix)]
    #[test]
    fn a_checkout_replaced_by_a_symlink_is_rejected() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = make_project(tmp.path(), "app");
        let elsewhere = make_project(tmp.path(), "elsewhere");
        let link = link_to(real.clone(), "default", "app");

        std::fs::remove_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &real).unwrap();

        assert!(resolve_target(&config_at(tmp.path()), &link).is_err());
    }

    #[test]
    fn workspace_filter_keeps_only_the_requested_scope() {
        let links = vec![
            link("work", "api", "2026-08-01T09:00:00Z"),
            link("personal", "blog", "2026-08-02T09:00:00Z"),
        ];
        let filtered = filter_workspace(links.clone(), Some("work"));
        assert_eq!(projects(&filtered), ["api"]);
        assert_eq!(filter_workspace(links.clone(), Some("absent")).len(), 0);
        assert_eq!(filter_workspace(links, None).len(), 2);
    }
}
