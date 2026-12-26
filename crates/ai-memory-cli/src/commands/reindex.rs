//! `ai-memory reindex` — rebuild the SQLite index from the wiki/ markdown.
//!
//! Walks the wiki tree, recreates workspaces/projects from each scope's
//! self-describing `_meta.md` manifest (preserving the ids the tree is keyed
//! by), and reindexes every page. This is the "DB is rebuildable from files"
//! guarantee made operable — e.g. to move a data dir onto a clean migration
//! lineage: drop the old `db/`, then `reindex` rebuilds it from the markdown.
//!
//! # Exception to invariant §16
//!
//! Like `reset`/`restore`, `reindex` is a documented exception to the
//! thin-HTTP-client rule: it opens the store directly and must run with the
//! server stopped (a live SQLite writer would race the rebuild). The sysinfo
//! guard enforces this.
//!
//! Episodic DB-only state (sessions, observations, handoffs, decay counters)
//! is NOT in the markdown and is not reconstructed; embeddings can be
//! recomputed afterwards via `ai-memory embed`.

use std::path::{Path, PathBuf};

use ai_memory_store::{DB_FILENAME, Store};
use ai_memory_wiki::Wiki;
use anyhow::{Context, Result, bail};
use tracing::info;

use crate::cli::ReindexArgs;
use crate::config::Config;
use crate::process_guard::{busy_message, sibling_processes};

/// Run the `reindex` subcommand.
///
/// # Errors
/// Returns an error if another `ai-memory` process is running, the store
/// fails to open (e.g. a divergent migration lineage — rebuild onto a fresh
/// `db/` instead), or a scope directory lacks its `_meta.md` manifest.
pub async fn run(config: &Config, _args: ReindexArgs) -> Result<()> {
    let i18n = &config.i18n;
    let siblings = sibling_processes();
    if !siblings.is_empty() {
        bail!(busy_message("reindex", &siblings));
    }

    // Guard: refuse to rebuild over a store that already holds data. A clean
    // store here means every table is empty, so everything the rebuild writes
    // is reconstructable from the wiki.
    let destination = Store::open(&config.data_dir)
        .context(i18n.text("cli-reindex-opening-store-for-reindex"))?;
    let target =
        destination.reader.reindex_target_status().await.context(
            i18n.text("cli-reindex-checking-whether-the-sqlite-store-is-clean-for-reindex"),
        )?;
    if !target.is_clean() {
        bail!(
            "{}", i18n.format("cli-reindex-refusing-to-reindex-into-a-non-empty-sqlite-store-counts-ai-memory-reindex-r", &[("value0", target.nonzero_summary().to_string()), ("value1", format!("{}", destination.db_path().display()))]));
    }
    destination.close().await;
    drop(destination);

    // Build into a staging store beside `db/`, not into the live database:
    // the rebuild writes workspace and project rows before it reads the pages,
    // so a page that fails to parse would otherwise leave those rows committed
    // in the live store and the clean-store guard above would then refuse the
    // retry after the operator fixes the input (#2658). The staged database is
    // published into place only on success, matching the atomic-write
    // invariant; a failed rebuild leaves the live `db/` untouched and clean, so
    // a corrected retry starts from the same empty store.
    let staging_root = staging_dir(&config.data_dir);
    let _ = std::fs::remove_dir_all(&staging_root);
    let staging =
        Store::open(&staging_root).context(i18n.text("cli-reindex-opening-store-for-reindex"))?;
    let wiki = Wiki::new(&config.data_dir, staging.writer.clone())
        .context(i18n.text("cli-reindex-opening-wiki"))?
        // Reindex is index-rebuild only; embeddings are recomputed separately
        // via `embed` so a missing/paid provider never blocks a rebuild.
        .without_embedder();

    let rebuild = wiki.reindex_all().await;
    // Close the staging store (final checkpoint) before any file move, whether
    // the rebuild succeeded or failed.
    drop(wiki);
    staging.close().await;
    drop(staging);

    let summary = match rebuild {
        Ok(summary) => summary,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging_root);
            return Err(error).context(i18n.text("cli-reindex-rebuilding-index-from-wiki"));
        }
    };

    publish_staged_db(&staging_root, &config.data_dir)
        .context(i18n.text("cli-reindex-rebuilding-index-from-wiki"))?;
    let _ = std::fs::remove_dir_all(&staging_root);
    info!(
        workspaces = summary.workspaces,
        projects = summary.projects,
        pages = summary.pages,
        "reindex complete"
    );
    println!(
        "{}",
        i18n.format(
            "cli-reindex-reindexed-pages-across-project-s-in-workspace-s-from",
            &[
                ("value0", format!("{}", summary.pages)),
                ("value1", format!("{}", summary.projects)),
                ("value2", format!("{}", summary.workspaces)),
                (
                    "value3",
                    format!("{}", config.data_dir.join("wiki").display())
                )
            ]
        )
    );
    if summary.skipped_collisions > 0 {
        println!(
            "{}", i18n.format("cli-reindex-skipped-page-s-whose-path-differs-from-an-indexed-page-only-by-case-or-unico", &[("value0", format!("{}", summary.skipped_collisions))]));
    }
    Ok(())
}

/// The staging data dir for a rebuild: a sibling of `db/` under the same data
/// dir, so publishing the finished database is a same-filesystem rename. The
/// process id disambiguates a stale directory left by an earlier crashed run.
fn staging_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(format!(".reindex-staging-{}", std::process::id()))
}

/// Move the staged database into `<data_dir>/db/`, replacing the empty
/// database the clean-store guard opened. The live `db/` was verified empty,
/// so this is the first time real index data lands there. The staged file
/// carries its owner-only mode through the rename.
fn publish_staged_db(staging_root: &Path, data_dir: &Path) -> Result<()> {
    let staged = staging_root.join("db").join(DB_FILENAME);
    let db_dir = data_dir.join("db");
    // The guard's open left an empty `memory.sqlite` (and possibly a truncated
    // `-wal`/`-shm`); remove them before the rename so a platform that refuses
    // rename-over-existing still succeeds. The staged store was checkpointed on
    // close, so it has no sidecars to carry over.
    for suffix in ["", "-wal", "-shm"] {
        let path = db_dir.join(format!("{DB_FILENAME}{suffix}"));
        if path.exists() {
            std::fs::remove_file(&path)
                .with_context(|| format!("removing the empty index file {}", path.display()))?;
        }
    }
    std::fs::rename(&staged, db_dir.join(DB_FILENAME)).with_context(|| {
        format!(
            "publishing the rebuilt index {} into {}",
            staged.display(),
            db_dir.display()
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_memory_core::{NewPage, PagePath, Tier};
    use tempfile::TempDir;

    #[tokio::test]
    async fn reindex_refuses_dirty_store() {
        let tmp = TempDir::new().unwrap();
        let config = Config {
            data_dir: tmp.path().to_path_buf(),
            ..Default::default()
        };

        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();
        store
            .writer
            .upsert_page(NewPage {
                workspace_id: ws,
                project_id: proj,
                path: PagePath::new("notes/stale.md").unwrap(),
                title: "stale".into(),
                body: "stale body".into(),
                tier: Tier::Semantic,
                frontmatter_json: serde_json::json!({}),
                pinned: false,
                links: Vec::new(),
                author_id: None,
                expires_at: None,
                entities: Vec::new(),
                evidence: Vec::new(),
                trust_class: None,
            })
            .await
            .unwrap();
        drop(store);

        let err = run(&config, ReindexArgs {}).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("refusing to reindex into a non-empty SQLite store"),
            "dirty DB must be rejected, got {err:#}"
        );
    }

    /// #2658: a rebuild that fails on a malformed page must leave the live
    /// store clean so the operator can retry after fixing the input. The
    /// rebuild is staged and published only on success, so a failed run never
    /// commits the workspace/project rows that would otherwise trip the
    /// clean-store guard on the retry.
    #[tokio::test]
    async fn failed_reindex_leaves_a_clean_store_so_a_corrected_retry_succeeds() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path();
        // The on-disk scope directory names are the literal ids the tree is
        // keyed by.
        let ws = "4bcda9c7-4fc8-4168-b70b-8fad7ba97b92";
        let proj = "9022a5b1-911d-4d45-97fd-0688764bab66";
        let proj_dir = data.join("wiki").join(ws).join(proj);
        std::fs::create_dir_all(&proj_dir).unwrap();
        std::fs::write(
            data.join("wiki").join(ws).join("_meta.md"),
            "---\nworkspace: default\ntype: Scope Manifest\n---\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("_meta.md"),
            "---\nproject: scratch\ntype: Scope Manifest\n---\n",
        )
        .unwrap();
        let note = proj_dir.join("note.md");
        std::fs::write(
            &note,
            "---\ntitle: [unclosed\ntype: Note\n---\n\n# Fixture note\n",
        )
        .unwrap();

        let config = Config {
            data_dir: data.to_path_buf(),
            ..Default::default()
        };

        // First run fails on the malformed frontmatter.
        run(&config, ReindexArgs {})
            .await
            .expect_err("a malformed page must fail the rebuild");

        // The live store must still be clean — the failed rebuild was staged,
        // not written into `db/`. Before #2658 the workspace and project rows
        // would already be committed here.
        let store = Store::open(data).unwrap();
        let target = store.reader.reindex_target_status().await.unwrap();
        assert!(
            target.is_clean(),
            "a failed reindex left rows in the live store: {}",
            target.nonzero_summary()
        );
        store.close().await;
        drop(store);

        // No staging directory is left behind.
        assert!(
            std::fs::read_dir(data)
                .unwrap()
                .filter_map(Result::ok)
                .all(|e| !e
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".reindex-staging-")),
            "a staging directory outlived the failed rebuild"
        );

        // Fix the input and retry: it must now succeed and rebuild the page.
        std::fs::write(
            &note,
            "---\ntitle: Fixture note\ntype: Note\n---\n\n# Fixture note\n",
        )
        .unwrap();
        run(&config, ReindexArgs {})
            .await
            .expect("retry after fixing the input must succeed");

        let store = Store::open(data).unwrap();
        let target = store.reader.reindex_target_status().await.unwrap();
        assert_eq!(target.pages, 1, "the corrected page must be indexed");
        assert_eq!(target.workspaces, 1);
        assert_eq!(target.projects, 1);
        store.close().await;
    }
}
