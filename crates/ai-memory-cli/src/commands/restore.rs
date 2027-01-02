//! `ai-memory restore --from <tarball>` — restore a backup tarball.
//!
//! Refuses to overwrite a non-empty data dir unless `--force` is given.
//! Refuses while another `ai-memory` process is alive.
//!
//! The live data is never touched before the archive has proven usable:
//! the tarball is extracted and validated into a staging directory beside
//! the live `wiki/` and `db/`, the restored store is opened there so any
//! pending migrations run (and a corrupt snapshot fails loudly), and only
//! then are the live directories swapped out by rename. A truncated
//! archive, an entry outside the allowed layout, or a snapshot the current
//! binary cannot open therefore leaves the existing data exactly as it was
//! — the moment a restore fails is the moment the operator has no other
//! copy, so the previous state must survive it.
//!
//! A backup's `config.toml` is code-bearing: it can name commands the server
//! runs (`[auto_improve.eval]`), where consolidated memory is sent (provider
//! URLs and headers, admission webhooks) and how much is redacted
//! (`[sanitize]`). A restore therefore keeps an existing live config and saves
//! the archived one beside it as `config.toml.from-backup` for review;
//! `--with-config` restores it in place, and a data dir with no config gets
//! the archived one as before. An explicit config outside that location is
//! kept and still supplies the API-key pepper.
//!
//! The wiki's own `.git` is code-bearing too: git runs hooks, and a config can
//! name a command for `git status` (`core.fsmonitor`) or point at other hooks.
//! A restore extracts only git's data from it (objects, refs, logs, HEAD, the
//! index) and installs a freshly generated config; every other file there, any
//! nested repository and any `.git` that is not a directory are left out and
//! named in the output.
//!
//! # Exception to invariant §16
//!
//! `restore` is one of the documented exceptions to the rule that the CLI
//! is always a thin HTTP client. Restoration is a lifecycle operation that
//! fundamentally requires the server to be stopped: extracting a tarball
//! over a live SQLite WAL writer would corrupt the database. The sysinfo
//! guard at the top of `run` enforces this precondition by refusing to
//! proceed when any sibling `ai-memory` process is detected.

use ai_memory_store::Store;
use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use std::path::{Component, Path, PathBuf};
use tracing::{info, warn};

use super::path_util::display_path;
use crate::cli::RestoreArgs;
use crate::config::Config;
use crate::process_guard::{busy_message, sibling_processes};

/// Data-dir directories a restore replaces wholesale: whatever the archive
/// holds for each takes the live one's place, and a directory the archive
/// lacks is retired rather than merged with the archive's state. `logs/`,
/// `models/`, `raw/` and anything else beside them are never touched.
const REPLACED_DIRS: &[&str] = &["wiki", "db"];

/// The one file a restore can replace: only when the archive carries it, and
/// only with `--with-config` or when the data dir has none.
const CONFIG_FILE: &str = "config.toml";

/// Where an archived config goes when the live one is kept.
const CONFIG_FROM_BACKUP_FILE: &str = "config.toml.from-backup";

/// What a restore did with the archive's `config.toml`.
#[derive(Debug, PartialEq, Eq)]
enum ConfigOutcome {
    /// The archive carried no config; the live one, if any, is untouched.
    NotInArchive,
    /// The archived config is now at `<data_dir>/config.toml`.
    Restored,
    /// The live config was kept and the archived one saved at this path.
    SavedBeside(PathBuf),
}

/// The archived config's place: live when asked for or when there is none,
/// otherwise beside the live one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigPlacement {
    Absent,
    Install,
    Divert,
}

/// Which archive layout `restore` expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveMode {
    /// Standard `ai-memory backup` tarball: strict data-only layout allowlist.
    StandardBackup,
    /// Boot-time pre-migration package (`create_pre_migration_backup`): full
    /// data-dir snapshot where only `config.toml`, `db/memory.sqlite`,
    /// `db/memory.sqlite-wal`, and `wiki/*` are extracted and other safe
    /// entries are skipped.
    PreMigrationPackage,
}

/// Disposition of a validated tar entry during extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryDisposition {
    /// Extract this entry into staging.
    Extract,
    /// Skip this safe non-data entry (only in [`ArchiveMode::PreMigrationPackage`]).
    SkipNonData,
}

/// Summary of entries skipped or filtered while unpacking an archive.
#[derive(Debug, Default)]
struct UnpackSummary {
    left_out_git: Vec<PathBuf>,
    skipped_non_data: usize,
}

/// Lock a directory a restore creates down to owner-only (`0700`).
///
/// A backup holds the SQLite database (API-key hashes, session and
/// observation text) and `config.toml` (the token pepper and provider
/// credentials). The archive is extracted with `set_preserve_permissions`
/// off, so without this every restored file lands at the process umask —
/// world- or group-readable on a shared host. These helpers restrict the
/// roots a restore *creates*; an existing data dir is left as the operator
/// set it, since it may be shared on purpose. A no-op off Unix, where the
/// mode bits do not apply.
#[cfg(unix)]
fn restrict_dir_to_owner(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

/// Lock a file a restore creates down to owner-only (`0600`). See
/// [`restrict_dir_to_owner`].
#[cfg(unix)]
fn restrict_file_to_owner(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_dir_to_owner(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn restrict_file_to_owner(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Lock the staged `wiki/` and `db/` roots and the two secret-bearing files
/// (the SQLite database and `config.toml`) down to the owner before they are
/// renamed into a data dir that may be shared. The directory modes alone bar
/// a non-owner from traversing in; the file modes are defence in depth.
fn restrict_staged_tree(staging: &Path) -> Result<()> {
    for dir in REPLACED_DIRS {
        let staged = staging.join(dir);
        if staged.is_dir() {
            restrict_dir_to_owner(&staged)
                .with_context(|| format!("restricting permissions on {}", staged.display()))?;
        }
    }
    for db_file in ["memory.sqlite", "memory.sqlite-wal"] {
        let staged_db = staging.join("db").join(db_file);
        if staged_db.is_file() {
            restrict_file_to_owner(&staged_db)
                .with_context(|| format!("restricting permissions on {}", staged_db.display()))?;
        }
    }
    let staged_config = staging.join(CONFIG_FILE);
    if staged_config.is_file() {
        restrict_file_to_owner(&staged_config)
            .with_context(|| format!("restricting permissions on {}", staged_config.display()))?;
    }
    Ok(())
}

/// Run the `restore` subcommand.
///
/// # Errors
/// Returns an error if another `ai-memory` process is running, the
/// data dir is non-empty without `--force`, the tarball cannot be
/// extracted, or the restored store fails to open. In every one of those
/// cases the live data dir is left as it was.
pub async fn run(config: &Config, args: RestoreArgs, config_path: Option<&Path>) -> Result<()> {
    let i18n = &config.i18n;
    let siblings = sibling_processes();
    if !siblings.is_empty() {
        bail!(busy_message("restore", &siblings));
    }

    if !args.from.is_file() {
        bail!(
            "{}",
            i18n.format(
                "cli-restore-source-tarball-not-found",
                &[("value0", format!("{}", args.from.display()))]
            )
        );
    }

    let archive_mode = if args.pre_migration_package {
        ArchiveMode::PreMigrationPackage
    } else {
        ArchiveMode::StandardBackup
    };
    let kept_explicit_config =
        config_path.filter(|path| !explicit_config_is_replaced(path, &config.data_dir));
    let outcome = restore_data_dir_with_options(
        &config.i18n,
        &config.data_dir,
        &args.from,
        args.force,
        args.with_config,
        kept_explicit_config,
        config.auth.token_pepper.as_deref(),
        args.accept_legacy_api_key_pepper,
        archive_mode,
    )
    .await?;
    info!("restore complete");
    println!(
        "{}",
        i18n.format(
            "cli-restore-restored",
            &[
                ("value0", format!("{}", args.from.display())),
                ("value1", format!("{}", config.data_dir.display()))
            ]
        )
    );
    match (outcome, kept_explicit_config) {
        (ConfigOutcome::NotInArchive, _) => {}
        (ConfigOutcome::Restored, None) => println!("{}", i18n.text("cli-restore-restored-the-backup-s-config-toml")),
        (ConfigOutcome::SavedBeside(path), None) => println!(
            "{}", i18n.format("cli-restore-kept-the-live-config-toml-the-backup-s-copy-is-at-a-config-can-run-commands", &[("value0", format!("{}", path.display()))])),
        (outcome, Some(path)) => {
            let backup_copy = if let ConfigOutcome::SavedBeside(path) = outcome {
                path
            } else {
                config.data_dir.join(CONFIG_FILE)
            };
            println!(
                "{}",
                i18n.format(
                    "cli-restore-kept-explicit-config",
                    &[
                        ("value0", display_path(path)),
                        ("value1", display_path(&backup_copy)),
                    ],
                )
            );
        }
    }
    Ok(())
}

/// Whether the explicit path would load an archived config installed by a
/// rename to `<data_dir>/config.toml`.
fn explicit_config_is_replaced(path: &Path, data_dir: &Path) -> bool {
    let live = data_dir.join(CONFIG_FILE);
    if path == live {
        return true;
    }
    // Match aliases of the parent without following the final entry, which
    // the rename replaces even if it is a symlink.
    if path.file_name() == live.file_name()
        && let Some(parent) = path.parent()
    {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if matches!((parent.canonicalize(), data_dir.canonicalize()), (Ok(parent), Ok(data_dir)) if parent == data_dir)
        {
            return true;
        }
    }
    // A path linking to a regular live config will follow the new entry,
    // but an explicit path to the target of a live symlink will keep it.
    !live.is_symlink()
        && matches!((path.canonicalize(), live.canonicalize()), (Ok(path), Ok(live)) if path == live)
}

/// Stage, validate, then swap. Nothing under `data_dir` changes until the
/// archive has been fully extracted into a staging directory and the
/// staged store has opened; the live `wiki/`, `db/` and (when it is being
/// restored) `config.toml` are then exchanged for the staged copies by
/// rename and rolled back if any step of the exchange fails.
#[cfg(test)]
async fn restore_data_dir(
    i18n: &ai_memory_core::i18n::Localizer,
    data_dir: &Path,
    from: &Path,
    force: bool,
    with_config: bool,
) -> Result<ConfigOutcome> {
    restore_data_dir_with_legacy_pepper(i18n, data_dir, from, force, with_config, None, false).await
}

#[cfg(test)]
async fn restore_data_dir_with_legacy_pepper(
    i18n: &ai_memory_core::i18n::Localizer,
    data_dir: &Path,
    from: &Path,
    force: bool,
    with_config: bool,
    token_pepper: Option<&str>,
    accept_legacy_api_key_pepper: bool,
) -> Result<ConfigOutcome> {
    restore_data_dir_with_options(
        i18n,
        data_dir,
        from,
        force,
        with_config,
        None,
        token_pepper,
        accept_legacy_api_key_pepper,
        ArchiveMode::StandardBackup,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn restore_data_dir_with_options(
    i18n: &ai_memory_core::i18n::Localizer,
    data_dir: &Path,
    from: &Path,
    force: bool,
    with_config: bool,
    kept_explicit_config: Option<&Path>,
    token_pepper: Option<&str>,
    accept_legacy_api_key_pepper: bool,
    archive_mode: ArchiveMode,
) -> Result<ConfigOutcome> {
    let wiki = data_dir.join("wiki");
    let db = data_dir.join("db").join("memory.sqlite");
    let occupied = (wiki.is_dir() && std::fs::read_dir(&wiki)?.next().is_some()) || db.is_file();
    if occupied && !force {
        bail!(
            "refusing to restore: data dir at {} is non-empty (pass --force to overwrite)",
            data_dir.display(),
        );
    }
    let data_dir_existed = data_dir.exists();
    std::fs::create_dir_all(data_dir)?;
    if !data_dir_existed {
        // We created the restore root, so it is ours to lock down. An
        // existing data dir is left untouched — it may be shared on purpose.
        restrict_dir_to_owner(data_dir)
            .with_context(|| format!("restricting permissions on {}", data_dir.display()))?;
    }

    // Both scratch directories live inside the data dir so every move below
    // is a rename on one filesystem, never a copy that could half-complete.
    let stamp = format!(
        "{}-{}",
        jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S"),
        std::process::id()
    );
    let staging = data_dir.join(format!(".restore-staging-{stamp}"));
    let previous = data_dir.join(format!(".restore-previous-{stamp}"));

    let outcome = stage_then_swap(
        i18n,
        data_dir,
        from,
        &staging,
        &previous,
        with_config,
        kept_explicit_config,
        token_pepper,
        accept_legacy_api_key_pepper,
        archive_mode,
    )
    .await;
    // The staging dir is scratch in every outcome: on success its contents
    // were moved into place, on failure the live data was never touched.
    if staging.exists()
        && let Err(e) = std::fs::remove_dir_all(&staging)
    {
        warn!(path = %staging.display(), error = %e, "could not remove restore staging dir");
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                i18n,
                format!(
                    "warning: could not remove staging dir {} ({e}); delete it by hand",
                    staging.display()
                )
            )
        );
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn stage_then_swap(
    i18n: &ai_memory_core::i18n::Localizer,
    data_dir: &Path,
    from: &Path,
    staging: &Path,
    previous: &Path,
    with_config: bool,
    kept_explicit_config: Option<&Path>,
    token_pepper: Option<&str>,
    accept_legacy_api_key_pepper: bool,
    archive_mode: ArchiveMode,
) -> Result<ConfigOutcome> {
    std::fs::create_dir(staging)
        .with_context(|| format!("creating staging dir {}", staging.display()))?;
    // The staging dir briefly holds the archive's SQLite database and config
    // before they are swapped live; lock it to the owner before extraction.
    restrict_dir_to_owner(staging)
        .with_context(|| format!("restricting permissions on {}", staging.display()))?;

    // 1. Extract into staging, validating every entry on the way. A
    //    truncated gzip stream, an unreadable member or a path outside the
    //    allowed layout fails here, with the live data still untouched.
    let file = std::fs::File::open(from).with_context(|| format!("opening {}", from.display()))?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let unpacked = unpack_checked_archive_with_mode(&mut archive, staging, archive_mode)
        .with_context(|| format!("extracting {} into {}", from.display(), staging.display()))?;
    if unpacked.skipped_non_data > 0 {
        info!(
            count = unpacked.skipped_non_data,
            "restore skipped non-data entries from pre-migration package"
        );
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                i18n,
                format!(
                    "ai-memory: skipped {} non-data entry/entries from the pre-migration package",
                    unpacked.skipped_non_data
                )
            )
        );
    }
    let left_out = unpacked.left_out_git;
    if !left_out.is_empty() {
        let names: Vec<String> = left_out
            .iter()
            .take(5)
            .map(|path| path.display().to_string())
            .collect();
        let more = left_out.len().saturating_sub(names.len());
        let listed = if more == 0 {
            names.join(", ")
        } else {
            format!("{} and {more} more", names.join(", "))
        };
        warn!(
            count = left_out.len(),
            "restore left out wiki git files git could run"
        );
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                i18n,
                format!(
                    "ai-memory: left out {} file(s) from the backup's wiki git directory that git could run or follow ({listed}); the wiki's git config was rebuilt",
                    left_out.len()
                )
            )
        );
    }
    // tar stops at its zero header, before the gzip decoder necessarily reads
    // the checksum/size trailer. Finish the member before trusting its files.
    // https://docs.rs/tar/latest/tar/struct.Archive.html#method.set_ignore_zeros
    std::io::copy(&mut archive.into_inner(), &mut std::io::sink())
        .with_context(|| format!("verifying gzip stream in {}", from.display()))?;
    info!(from = %from.display(), into = %staging.display(), "tarball extracted into staging");

    let placement = if !staging.join(CONFIG_FILE).is_file() {
        ConfigPlacement::Absent
    } else if with_config || !data_dir.join(CONFIG_FILE).exists() {
        ConfigPlacement::Install
    } else {
        ConfigPlacement::Divert
    };

    if placement == ConfigPlacement::Install {
        let source = std::fs::read_to_string(staging.join(CONFIG_FILE))
            .context(i18n.text("cli-restore-reading-backup-config"))?;
        // Parser errors can include the input line and its credentials.
        crate::config::validate_toml_syntax(&source)
            .map_err(|_| anyhow::anyhow!(i18n.text("cli-restore-backup-config-invalid-toml")))?;
    }

    // 2. Open + drop the staged store so refinery applies any pending
    //    migrations and the SQLite file is validated — still before anything
    //    live is touched. Dropping the store joins the writer thread and
    //    closes every connection, so the directory can be renamed afterwards
    //    on Windows as well.
    let store =
        Store::open_snapshot(staging).context("opening restored store from its snapshot")?;
    let has_api_credentials = store.reader.api_credentials_exist().await?;
    let has_pepper_verifier = store
        .reader
        .api_credential_pepper_verifier()
        .await?
        .is_some();
    if has_api_credentials && !has_pepper_verifier {
        if !accept_legacy_api_key_pepper {
            bail!(
                "the backup contains API keys but predates token-pepper verification; restore the original [auth].token_pepper and rerun with --accept-legacy-api-key-pepper to confirm it (the live data was not changed)"
            );
        }
        let pepper = token_pepper
            .filter(|value| !value.trim().is_empty())
            .context(
                "--accept-legacy-api-key-pepper requires the original non-blank [auth].token_pepper",
            )?;
        let verifier = ai_memory_store::password::hash_password(pepper.to_owned())
            .await
            .context("binding the confirmed legacy API-key pepper")?;
        if !store
            .writer
            .bind_api_credential_pepper_verifier(verifier)
            .await?
        {
            bail!("the restored API-key pepper verifier could not be bound");
        }
    }
    // The restore must not leave a server that refuses to start: the pepper
    // the next `serve` loads must match the restored API keys (#2172).
    // Installing the archive's config affects that pepper only if serve
    // would load it instead of a kept explicit config.
    if has_api_credentials {
        let installed_pepper = if placement == ConfigPlacement::Install {
            Config::load_with_runtime_env(
                Some(&staging.join(CONFIG_FILE)),
                Some(data_dir.to_path_buf()),
                crate::config::RuntimeEnv::from_process(),
            )
            .context("loading the backup's config.toml (the live data was not changed)")?
            .auth
            .token_pepper
        } else {
            None
        };
        let effective_pepper =
            if placement == ConfigPlacement::Install && kept_explicit_config.is_none() {
                installed_pepper.as_deref()
            } else {
                token_pepper
            };
        let matches = match (
            effective_pepper.filter(|value| !value.trim().is_empty()),
            store.reader.api_credential_pepper_verifier().await?,
        ) {
            (Some(pepper), Some(verifier)) => {
                ai_memory_store::password::verify_password(pepper.to_owned(), verifier)
                    .await
                    .context("verifying the live API-key pepper against the backup")?
            }
            _ => false,
        };
        if !matches {
            if let Some(path) = kept_explicit_config {
                bail!(
                    "{}",
                    i18n.format(
                        "cli-restore-explicit-config-pepper-mismatch",
                        &[("value0", display_path(path))],
                    )
                );
            }
            if placement == ConfigPlacement::Install {
                bail!(
                    "the backup's config.toml does not supply the [auth].token_pepper its API \
                     keys were hashed with, so the restored server would refuse to start; set \
                     the original pepper (AI_MEMORY_AUTH__TOKEN_PEPPER, or token_pepper in that \
                     config) before retrying (the live data was not changed)"
                );
            }
            if placement == ConfigPlacement::Absent {
                bail!(
                    "the backup does not contain config.toml and the configured \
                     [auth].token_pepper is missing or does not match its API keys; restore \
                     the original config or token_pepper before retrying (the live data \
                     was not changed)"
                );
            }
            bail!(
                "the backup's API keys were hashed with a different [auth].token_pepper than \
                 the live config's; rerun with --with-config to restore the backup's \
                 config.toml, or set the live config's token_pepper to the original (the live \
                 data was not changed)"
            );
        }
    }
    drop(store);

    // Extraction dropped the archive's permission bits, so the restored tree
    // sits at the process umask. Lock its roots and secret files down before
    // they move into a data dir that may be shared.
    restrict_staged_tree(staging)?;

    // 3. Exchange the live directories for the staged ones.
    swap_into_place(i18n, data_dir, staging, previous, placement)?;
    info!(into = %data_dir.display(), "restored data swapped into place");

    Ok(match placement {
        ConfigPlacement::Absent => ConfigOutcome::NotInArchive,
        ConfigPlacement::Install => ConfigOutcome::Restored,
        ConfigPlacement::Divert => {
            ConfigOutcome::SavedBeside(data_dir.join(CONFIG_FROM_BACKUP_FILE))
        }
    })
}

/// Move the staged config beside the live one, owner-only: it can hold the
/// API-key pepper and other credentials.
fn save_archived_config(staged: &Path, beside: &Path) -> std::io::Result<()> {
    restrict_file_to_owner(staged)?;
    std::fs::rename(staged, beside)
}

/// Move the live entries aside into `previous`, move the staged entries
/// into place, then discard `previous`. Every step is a same-filesystem
/// rename; if one fails, the moves already made are reversed so the data
/// dir ends up as it started.
fn swap_into_place(
    i18n: &ai_memory_core::i18n::Localizer,
    data_dir: &Path,
    staging: &Path,
    previous: &Path,
    placement: ConfigPlacement,
) -> Result<()> {
    std::fs::create_dir(previous).with_context(|| format!("creating {}", previous.display()))?;
    // `previous` holds the live wiki/ and db/ while the swap runs; keep it
    // owner-only so the old database is not briefly exposed on a shared host.
    restrict_dir_to_owner(previous)
        .with_context(|| format!("restricting permissions on {}", previous.display()))?;

    // Entries moved from the data dir into `previous`, and staged entries
    // already placed live: the two lists a rollback has to undo.
    let mut moved_aside: Vec<&str> = Vec::new();
    let mut placed: Vec<&str> = Vec::new();

    let exchange = (|| -> Result<()> {
        let config = (placement == ConfigPlacement::Install).then_some(&CONFIG_FILE);
        for name in REPLACED_DIRS.iter().chain(config) {
            let live = data_dir.join(name);
            if live.exists() {
                std::fs::rename(&live, previous.join(name))
                    .with_context(|| format!("moving {} aside", live.display()))?;
                moved_aside.push(name);
            }
        }
        for name in REPLACED_DIRS.iter().chain(config) {
            let staged = staging.join(name);
            if staged.exists() {
                std::fs::rename(&staged, data_dir.join(name))
                    .with_context(|| format!("moving {} into place", staged.display()))?;
                placed.push(name);
            }
        }
        if placement == ConfigPlacement::Divert {
            // Keep the previous data until the sidecar rename succeeds. This
            // must be the last fallible step because it replaces any old copy.
            let beside = data_dir.join(CONFIG_FROM_BACKUP_FILE);
            save_archived_config(&staging.join(CONFIG_FILE), &beside)
                .with_context(|| format!("moving {} into place", beside.display()))?;
        }
        Ok(())
    })();

    if let Err(e) = exchange {
        if let Err(rollback_err) = roll_back(data_dir, previous, &placed, &moved_aside) {
            bail!(
                "INCONSISTENT STATE: restore swap failed ({e:#}) and moving the previous data \
                 back also failed ({rollback_err:#}); the pre-restore wiki/ and db/ are under {} \
                 — move them back into {} by hand",
                previous.display(),
                data_dir.display(),
            );
        }
        if let Err(cleanup_error) = std::fs::remove_dir(previous) {
            warn!(path = %previous.display(), error = %cleanup_error, "could not remove empty restore rollback dir");
        }
        return Err(e.context("restore swap failed; the previous data was moved back into place"));
    }

    // The previous data is only discarded once the restored copy is live —
    // the documented `--force` semantics, now applied last instead of first.
    if let Err(e) = std::fs::remove_dir_all(previous) {
        warn!(path = %previous.display(), error = %e, "could not remove pre-restore data");
        eprintln!(
            "{}",
            crate::localization::diagnostic(
                i18n,
                format!(
                    "warning: restore succeeded but the pre-restore data under {} could not be \
             removed ({e}); delete it by hand",
                    previous.display()
                )
            )
        );
    }
    Ok(())
}

/// Undo a partial swap: remove whatever staged entries were already placed
/// live, then move the previous entries back. Placed entries are removed
/// before their predecessors return so a rename never finds its target
/// occupied.
fn roll_back(
    data_dir: &Path,
    previous: &Path,
    placed: &[&str],
    moved_aside: &[&str],
) -> Result<()> {
    for name in placed {
        let live = data_dir.join(name);
        remove_path(&live).with_context(|| format!("removing half-placed {}", live.display()))?;
    }
    for name in moved_aside {
        let parked = previous.join(name);
        std::fs::rename(&parked, data_dir.join(name))
            .with_context(|| format!("moving {} back", parked.display()))?;
    }
    Ok(())
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Extract every allowed entry into `data_dir` and return the wiki git files
/// left out ([`wiki_git_entry_kept`]). When the archive carried the wiki's
/// `.git`, its config is replaced by a freshly generated one.
#[cfg(test)]
fn unpack_checked_archive<R: std::io::Read>(
    archive: &mut tar::Archive<R>,
    data_dir: &Path,
) -> Result<Vec<PathBuf>> {
    Ok(
        unpack_checked_archive_with_mode(archive, data_dir, ArchiveMode::StandardBackup)?
            .left_out_git,
    )
}

/// Extract every allowed entry into `data_dir` under `mode`, returning both
/// the wiki git files left out ([`wiki_git_entry_kept`]) and the count of
/// non-data entries skipped under [`ArchiveMode::PreMigrationPackage`].
fn unpack_checked_archive_with_mode<R: std::io::Read>(
    archive: &mut tar::Archive<R>,
    data_dir: &Path,
    mode: ArchiveMode,
) -> Result<UnpackSummary> {
    archive.set_preserve_permissions(false);
    let mut summary = UnpackSummary::default();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let entry_type = entry.header().entry_type();
        match classify_restore_entry(&path, entry_type, mode)? {
            EntryDisposition::Extract => {}
            EntryDisposition::SkipNonData => {
                summary.skipped_non_data += 1;
                continue;
            }
        }
        if !wiki_git_entry_kept(&path, entry_type) {
            summary.left_out_git.push(path);
            continue;
        }
        entry
            .unpack_in(data_dir)
            .with_context(|| format!("extracting {}", path.display()))?;
    }
    let git_dir = data_dir.join("wiki").join(".git");
    if git_dir.is_dir() {
        let config = ai_memory_wiki::fresh_repository_config()
            .context("generating a git config for the restored wiki")?;
        std::fs::write(git_dir.join("config"), config)
            .with_context(|| format!("writing {}", git_dir.join("config").display()))?;
    }
    Ok(summary)
}

/// `component` as a case-insensitive, HFS+ or Windows filesystem resolves
/// it: lowercased, without the code points HFS+ ignores in names, without an
/// NTFS stream suffix (`name::$DATA`) and without the trailing dots and spaces
/// Windows ignores.
fn filesystem_name(component: &std::ffi::OsStr) -> String {
    let name: String = component
        .to_string_lossy()
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{200C}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{206A}'..='\u{206F}' | '\u{FEFF}'
            )
        })
        .collect::<String>()
        .to_ascii_lowercase();
    let name = name.split(':').next().unwrap_or_default();
    name.trim_end_matches(['.', ' ']).to_owned()
}

/// Whether `component` names a git directory as git itself would resolve it,
/// including the Windows 8.3 short names a `.git` can get (`GIT~1`, or
/// `GIT~2` once another name took the first, or the hashed `GI7EB…~N`).
fn is_git_dir_name(component: &std::ffi::OsStr) -> bool {
    let name = filesystem_name(component);
    let short_tail = |rest: &str| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    name == ".git"
        || name.strip_prefix("git~").is_some_and(short_tail)
        || (name.starts_with("gi7eb")
            && name
                .split_once('~')
                .is_some_and(|(_, rest)| short_tail(rest)))
}

/// Names that let a directory under the wiki's `.git` act as a repository
/// of its own or point git somewhere else. They are left out anywhere below
/// the top level of `.git` (where `config` is regenerated and the rest is
/// left out by [`is_git_data_file`]); `HEAD` is allowed only as `.git/HEAD`
/// and `.git/logs/HEAD`.
const NESTED_GIT_NAMES: &[&str] = &[
    "head",
    "objects",
    "hooks",
    "config",
    "config.worktree",
    "commondir",
    "gitdir",
    "worktrees",
    "modules",
];

/// Files under the wiki repository's `.git` that hold only git's data, which
/// git reads but never runs: everything else there (hooks, the config,
/// `config.worktree`, `commondir`, `worktrees/`, `modules/`, `info/attributes`,
/// alternates) is left out of a restore. `inner` is the path below `.git`,
/// each part spelled as [`filesystem_name`] resolves it.
fn is_git_data_file(inner: &str) -> bool {
    const FILES: &[&str] = &[
        "head",
        "orig_head",
        "fetch_head",
        "commit_editmsg",
        "description",
        "index",
        "packed-refs",
        "info/exclude",
        "info/refs",
    ];
    if FILES.contains(&inner) || inner.starts_with("refs/") || inner.starts_with("logs/") {
        return true;
    }
    inner.starts_with("objects/")
        && !matches!(
            inner,
            "objects/info/alternates" | "objects/info/http-alternates"
        )
}

/// Whether a restore extracts this (already validated) entry. Outside the
/// wiki's `.git` every allowed path is kept, except anything under a nested
/// git directory and any file named `HEAD`. Git treats a directory holding
/// `HEAD`, `objects/` and `refs/` as a repository of its own and reads its
/// `config`, so without a `HEAD` no restored folder can become one; wiki
/// pages never use that name. Inside the wiki's `.git`, nothing below the top
/// level may carry a name from [`NESTED_GIT_NAMES`] (so `logs/` or `refs/`
/// cannot become a repository either), directories are otherwise kept, and
/// files only when they are git's data ([`is_git_data_file`]). A `.git` that
/// is a file (a gitlink naming another directory) is left out.
fn wiki_git_entry_kept(path: &Path, entry_type: tar::EntryType) -> bool {
    let parts: Vec<&std::ffi::OsStr> = path.components().map(Component::as_os_str).collect();
    let Some(git_at) = parts.iter().position(|part| is_git_dir_name(part)) else {
        return entry_type.is_dir()
            || parts
                .last()
                .is_none_or(|name| filesystem_name(name) != "head");
    };
    if git_at != 1 || parts.first().is_none_or(|first| *first != "wiki") || parts[1] != ".git" {
        return false;
    }
    let inner: Vec<String> = parts[2..]
        .iter()
        .map(|part| filesystem_name(part))
        .collect();
    let joined = inner.join("/");
    if parts[2..].iter().any(|part| is_git_dir_name(part)) {
        return false;
    }
    let nested_name = inner
        .iter()
        .skip(1)
        .any(|name| NESTED_GIT_NAMES.contains(&name.as_str()));
    if nested_name && joined != "logs/head" {
        return false;
    }
    if entry_type.is_dir() {
        return true;
    }
    !inner.is_empty() && is_git_data_file(&joined)
}

/// The backup writes `db/memory.sqlite` via `tar::Builder`'s default sparse
/// detection: on a sparse SQLite snapshot the entry type is GNU-sparse
/// (header byte `S`), not plain `Regular` — `tar::EntryType::is_file()` is
/// `false` for it even though it is a hole-encoded regular file. `tar`
/// already expands the sparse blocks to their full logical content while
/// iterating entries (see `Archive::parse_sparse_header`), so `unpack_in`
/// on such an entry writes byte-identical content to a non-sparse one.
fn is_regular_file(entry_type: tar::EntryType) -> bool {
    entry_type.is_file() || entry_type == tar::EntryType::GNUSparse
}

#[cfg(test)]
fn validate_restore_entry(path: &Path, entry_type: tar::EntryType) -> Result<()> {
    classify_restore_entry(path, entry_type, ArchiveMode::StandardBackup).map(|_| ())
}

fn classify_restore_entry(
    path: &Path,
    entry_type: tar::EntryType,
    mode: ArchiveMode,
) -> Result<EntryDisposition> {
    // Run unsafe-path, link, and entry-type checks unconditionally BEFORE
    // deciding whether to skip a non-data entry so hostile entries hidden
    // under skipped paths are always rejected.
    if path.as_os_str().is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_)))
    {
        bail!("backup contains unsafe path: {}", path.display());
    }
    if entry_type.is_symlink() || entry_type.is_hard_link() {
        bail!("backup contains unsupported link entry: {}", path.display());
    }
    if !(is_regular_file(entry_type) || entry_type.is_dir()) {
        bail!("backup contains unsupported entry type: {}", path.display());
    }
    let path_str = path.to_string_lossy();
    let allowed = match mode {
        ArchiveMode::StandardBackup => {
            if entry_type.is_dir() {
                path_str == "wiki" || path_str.starts_with("wiki/") || path_str == "db"
            } else {
                path_str == "config.toml"
                    || path_str == "db/memory.sqlite"
                    || path_str.starts_with("wiki/")
            }
        }
        ArchiveMode::PreMigrationPackage => {
            if entry_type.is_dir() {
                path_str == "wiki" || path_str.starts_with("wiki/") || path_str == "db"
            } else {
                path_str == "config.toml"
                    || path_str == "db/memory.sqlite"
                    || path_str == "db/memory.sqlite-wal"
                    || path_str.starts_with("wiki/")
            }
        }
    };
    if allowed {
        Ok(EntryDisposition::Extract)
    } else if mode == ArchiveMode::PreMigrationPackage {
        Ok(EntryDisposition::SkipNonData)
    } else {
        bail!("backup contains unexpected path: {}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_memory_core::{ApiCredentialId, NewUser, UserRole};

    fn archive_with_entry(path: &str, entry_type: tar::EntryType) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut bytes);
            let mut header = tar::Header::new_gnu();
            header.set_path(path).unwrap();
            header.set_entry_type(entry_type);
            if entry_type.is_symlink() || entry_type.is_hard_link() {
                header.set_link_name("/etc/passwd").unwrap();
            }
            let body: &[u8] = if entry_type.is_file() { b"body" } else { b"" };
            header.set_size(body.len() as u64);
            header.set_cksum();
            builder.append(&header, body).unwrap();
            builder.finish().unwrap();
        }
        bytes
    }

    #[test]
    fn restore_accepts_expected_backup_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut bytes);
            builder.append_dir("wiki", tmp.path()).unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_path("wiki/default/project/notes/x.md").unwrap();
            header.set_size(4);
            header.set_cksum();
            builder.append(&header, &b"body"[..]).unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_path("db/memory.sqlite").unwrap();
            header.set_size(0);
            header.set_cksum();
            builder.append(&header, &b""[..]).unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_path("config.toml").unwrap();
            header.set_size(0);
            header.set_cksum();
            builder.append(&header, &b""[..]).unwrap();
            builder.finish().unwrap();
        }

        let restore_dir = tempfile::TempDir::new().unwrap();
        let mut archive = tar::Archive::new(bytes.as_slice());
        unpack_checked_archive(&mut archive, restore_dir.path()).unwrap();
        assert!(
            restore_dir
                .path()
                .join("wiki/default/project/notes/x.md")
                .is_file()
        );
        assert!(restore_dir.path().join("db/memory.sqlite").is_file());
        assert!(restore_dir.path().join("config.toml").is_file());
    }

    #[test]
    fn restore_rejects_link_entries() {
        for entry_type in [tar::EntryType::symlink(), tar::EntryType::hard_link()] {
            let bytes = archive_with_entry("wiki/link.md", entry_type);
            let restore_dir = tempfile::TempDir::new().unwrap();
            let mut archive = tar::Archive::new(bytes.as_slice());
            let err = unpack_checked_archive(&mut archive, restore_dir.path()).unwrap_err();
            assert!(err.to_string().contains("unsupported link entry"));
        }
    }

    #[test]
    fn validate_restore_entry_accepts_gnu_sparse_for_the_sqlite_path() {
        validate_restore_entry(Path::new("db/memory.sqlite"), tar::EntryType::GNUSparse)
            .expect("a GNU-sparse db/memory.sqlite entry is a regular file, just hole-encoded");
    }

    #[test]
    fn validate_restore_entry_still_rejects_gnu_sparse_at_an_unexpected_path() {
        let err =
            validate_restore_entry(Path::new("secret.txt"), tar::EntryType::GNUSparse).unwrap_err();
        assert!(
            err.to_string().contains("unexpected path"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn restore_rejects_unexpected_or_unsafe_paths() {
        for path in ["../config.toml", "/tmp/x"] {
            let err = validate_restore_entry(Path::new(path), tar::EntryType::file()).unwrap_err();
            assert!(
                err.to_string().contains("unsafe path"),
                "unexpected error for {path}: {err}"
            );
        }

        let path = "db/extra.sqlite";
        let bytes = archive_with_entry(path, tar::EntryType::file());
        let restore_dir = tempfile::TempDir::new().unwrap();
        let mut archive = tar::Archive::new(bytes.as_slice());
        let err = unpack_checked_archive(&mut archive, restore_dir.path()).unwrap_err();
        assert!(
            err.to_string().contains("unexpected path"),
            "unexpected error for {path}: {err}"
        );
    }

    #[cfg(target_os = "linux")]
    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        ai_memory_core::lower_hex(hasher.finalize())
    }

    /// Whether the `tar` on PATH is GNU tar with sparse support, so the
    /// real-fixture test below can be skipped everywhere else (musl/BSD
    /// `tar`, or no `tar` at all) without breaking those environments.
    #[cfg(target_os = "linux")]
    fn gnu_tar_with_sparse_available() -> bool {
        std::process::Command::new("tar")
            .arg("--version")
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("GNU tar"))
    }

    /// Reproduces #718: the backup command's `tar::Builder` (default
    /// `sparse: true`) writes `db/memory.sqlite` as a GNU-sparse entry
    /// whenever the SQLite snapshot has real holes on disk. This builds an
    /// actual sparse file, archives it with real GNU tar (never a hand-built
    /// header — that would prove nothing about whether unpacking works), and
    /// asserts the restored file is byte-identical to the original logical
    /// content.
    #[cfg(target_os = "linux")]
    #[test]
    fn restore_round_trips_a_real_gnu_sparse_sqlite_snapshot() {
        if !gnu_tar_with_sparse_available() {
            eprintln!(
                "skipping restore_round_trips_a_real_gnu_sparse_sqlite_snapshot: \
                 GNU tar with --sparse not available on PATH"
            );
            return;
        }

        use std::io::{Seek, SeekFrom, Write};

        let src = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(src.path().join("wiki/default/project/notes")).unwrap();
        std::fs::write(src.path().join("wiki/default/project/notes/a.md"), b"body").unwrap();
        std::fs::write(src.path().join("config.toml"), b"# cfg\n").unwrap();
        std::fs::create_dir_all(src.path().join("db")).unwrap();
        let sqlite_path = src.path().join("db/memory.sqlite");
        {
            let mut f = std::fs::File::create(&sqlite_path).unwrap();
            f.write_all(&[0xAB; 8192]).unwrap();
            // Seek far past the last write without writing the gap: on a
            // filesystem that supports holes (tmpfs, ext4, xfs, btrfs) this
            // leaves a real hole rather than allocated zero pages.
            f.seek(SeekFrom::Start(8 * 1024 * 1024)).unwrap();
            f.write_all(&[0xCD; 8192]).unwrap();
        }
        let expected_hash = sha256_hex(&std::fs::read(&sqlite_path).unwrap());

        let archive_dir = tempfile::TempDir::new().unwrap();
        let archive_path = archive_dir.path().join("backup.tar.gz");
        // Distributions may default to pax (`--format=posix`), which encodes
        // sparse files without the GNU-sparse entry type this test needs.
        let status = std::process::Command::new("tar")
            .arg("--format=gnu")
            .arg("--sparse")
            .arg("-czf")
            .arg(&archive_path)
            .arg("-C")
            .arg(src.path())
            .arg("config.toml")
            .arg("wiki")
            .arg("db/memory.sqlite")
            .status()
            .unwrap();
        assert!(
            status.success(),
            "GNU tar failed to build the fixture archive"
        );

        // Confirm the fixture actually reproduces the bug before trusting the
        // restore result: db/memory.sqlite must be a GNU-sparse entry, not a
        // plain regular file (which would exercise nothing new).
        {
            let file = std::fs::File::open(&archive_path).unwrap();
            let dec = GzDecoder::new(file);
            let mut ar = tar::Archive::new(dec);
            let mut found_sparse = false;
            for entry in ar.entries().unwrap() {
                let entry = entry.unwrap();
                if entry.path().unwrap().as_ref() == Path::new("db/memory.sqlite") {
                    found_sparse = entry.header().entry_type() == tar::EntryType::GNUSparse;
                }
            }
            assert!(
                found_sparse,
                "fixture archive did not encode db/memory.sqlite as GNU-sparse; \
                 test does not exercise #718"
            );
        }

        let restore_dir = tempfile::TempDir::new().unwrap();
        let file = std::fs::File::open(&archive_path).unwrap();
        let dec = GzDecoder::new(file);
        let mut ar = tar::Archive::new(dec);
        unpack_checked_archive(&mut ar, restore_dir.path()).unwrap();

        let restored = std::fs::read(restore_dir.path().join("db/memory.sqlite")).unwrap();
        assert_eq!(
            sha256_hex(&restored),
            expected_hash,
            "restored SQLite content must byte-match the original logical content"
        );
        assert!(restore_dir.path().join("config.toml").is_file());
        assert!(
            restore_dir
                .path()
                .join("wiki/default/project/notes/a.md")
                .is_file()
        );
    }

    // ---- stage → validate → swap: a failed restore leaves the live data alone ----

    /// A populated data dir as an operator has it: a wiki page, a database
    /// file (never opened by these tests, so any bytes do), the config, and
    /// the neighbours `logs/` and `raw/` that a restore must never touch.
    fn seed_live_data(dir: &Path) {
        std::fs::create_dir_all(dir.join("wiki/default/project/notes")).unwrap();
        std::fs::write(dir.join("wiki/default/project/notes/old.md"), b"old page").unwrap();
        std::fs::create_dir_all(dir.join("db")).unwrap();
        std::fs::write(dir.join("db/memory.sqlite"), b"old database bytes").unwrap();
        std::fs::write(dir.join("config.toml"), b"# old config\n").unwrap();
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("logs/app.log"), b"log").unwrap();
        std::fs::create_dir_all(dir.join("raw")).unwrap();
        std::fs::write(dir.join("raw/segment.jsonl"), b"{}").unwrap();
    }

    /// Scratch directories a restore leaves behind only when its cleanup
    /// failed: none may survive a run, successful or not.
    fn restore_scratch_dirs(data_dir: &Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(data_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".restore-"))
            })
            .collect()
    }

    fn assert_live_data_untouched(dir: &Path) {
        assert_eq!(
            std::fs::read(dir.join("wiki/default/project/notes/old.md")).unwrap(),
            b"old page"
        );
        assert_eq!(
            std::fs::read(dir.join("db/memory.sqlite")).unwrap(),
            b"old database bytes"
        );
        assert_eq!(
            std::fs::read(dir.join("config.toml")).unwrap(),
            b"# old config\n"
        );
        assert_eq!(std::fs::read(dir.join("logs/app.log")).unwrap(), b"log");
        assert_eq!(std::fs::read(dir.join("raw/segment.jsonl")).unwrap(), b"{}");
        let scratch = restore_scratch_dirs(dir);
        assert!(scratch.is_empty(), "scratch dirs left behind: {scratch:?}");
    }

    /// Bytes of a real, migrated `memory.sqlite` — what a `backup` tarball
    /// carries.
    fn migrated_sqlite_bytes() -> Vec<u8> {
        let tmp = tempfile::TempDir::new().unwrap();
        drop(Store::open(tmp.path()).unwrap());
        std::fs::read(tmp.path().join("db/memory.sqlite")).unwrap()
    }

    /// A snapshot holding one API key, with the pepper verifier bound to
    /// `pepper`, or none (a pre-verifier backup) when it is `None`.
    async fn api_key_sqlite_bytes(pepper: Option<&str>) -> Vec<u8> {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let user_id = store
            .writer
            .create_human_user(
                NewUser {
                    username: "legacy-restore-user".into(),
                    name: None,
                    email: None,
                },
                UserRole::User,
                None,
                false,
            )
            .await
            .unwrap();
        store
            .writer
            .create_api_credential(
                ApiCredentialId::new(),
                user_id,
                "legacy-key".into(),
                [0xA5; 32],
                Some("...test".into()),
            )
            .await
            .unwrap();
        assert!(
            store
                .reader
                .api_credential_pepper_verifier()
                .await
                .unwrap()
                .is_none()
        );
        if let Some(pepper) = pepper {
            let verifier = ai_memory_store::password::hash_password(pepper.to_owned())
                .await
                .unwrap();
            assert!(
                store
                    .writer
                    .bind_api_credential_pepper_verifier(verifier)
                    .await
                    .unwrap()
            );
        }
        let snapshot = tmp.path().join("legacy-snapshot.sqlite");
        store.reader.snapshot_to(snapshot.clone()).await.unwrap();
        drop(store);
        std::fs::read(snapshot).unwrap()
    }

    /// A gzipped tarball holding the given regular files.
    fn gz_tarball(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write as _;

        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            for (path, body) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_path(path).unwrap();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append(&header, *body).unwrap();
            }
            builder.finish().unwrap();
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&tar_bytes).unwrap();
        gz.finish().unwrap()
    }

    fn good_archive() -> Vec<u8> {
        let db = migrated_sqlite_bytes();
        gz_tarball(&[
            ("wiki/default/project/notes/new.md", b"new page"),
            ("db/memory.sqlite", db.as_slice()),
            ("config.toml", b"# restored config\n"),
        ])
    }

    fn write_tarball(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[tokio::test]
    async fn restore_force_keeps_live_data_when_the_tarball_is_not_a_gzip_stream() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let from = write_tarball(scratch.path(), "bad.tar.gz", b"this is not a gzip stream");

        let err = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();

        assert!(
            format!("{err:#}").contains("extracting"),
            "unexpected error: {err:#}"
        );
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_force_keeps_live_data_when_the_tarball_is_truncated() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let whole = good_archive();
        let from = write_tarball(scratch.path(), "cut.tar.gz", &whole[..whole.len() / 2]);

        let err = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();

        assert!(
            format!("{err:#}").contains("extracting"),
            "unexpected error: {err:#}"
        );
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_force_keeps_live_data_when_the_gzip_checksum_is_invalid() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let mut bytes = good_archive();
        // All tar entries are readable, but the gzip trailer's CRC32 is wrong.
        let checksum_offset = bytes.len() - 8;
        bytes[checksum_offset] ^= 0x80;
        let from = write_tarball(scratch.path(), "bad-crc.tar.gz", &bytes);

        let err = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();

        assert!(
            format!("{err:#}").contains("verifying gzip stream"),
            "unexpected error: {err:#}"
        );
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_force_keeps_live_data_when_the_gzip_trailer_is_missing() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let bytes = good_archive();
        // Keep the compressed tar, including its end marker, but remove the
        // gzip checksum and original-size trailer.
        let from = write_tarball(
            scratch.path(),
            "no-trailer.tar.gz",
            &bytes[..bytes.len() - 8],
        );

        let err = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();

        assert!(
            format!("{err:#}").contains("verifying gzip stream"),
            "unexpected error: {err:#}"
        );
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_force_keeps_live_data_when_an_entry_is_outside_the_allowed_layout() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        // Valid entries first, so extraction is already under way when the
        // stray one is met — the failure must still leave nothing behind.
        let db = migrated_sqlite_bytes();
        let from = write_tarball(
            scratch.path(),
            "stray.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", db.as_slice()),
                ("db/extra.sqlite", b"stray"),
            ]),
        );

        let err = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();

        assert!(
            format!("{err:#}").contains("unexpected path"),
            "unexpected error: {err:#}"
        );
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_force_keeps_live_data_when_the_restored_store_cannot_open() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let from = write_tarball(
            scratch.path(),
            "notadb.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", &[0xFF; 4096]),
            ]),
        );

        let err = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();

        assert!(
            format!("{err:#}").contains("opening restored store"),
            "unexpected error: {err:#}"
        );
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_force_keeps_live_data_when_the_snapshot_is_missing() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let from = write_tarball(
            scratch.path(),
            "missing-db.tar.gz",
            &gz_tarball(&[("wiki/default/project/notes/new.md", b"new page")]),
        );

        let error = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("initialized ai-memory database snapshot"));
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_force_keeps_live_data_when_the_snapshot_is_zero_bytes() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let from = write_tarball(
            scratch.path(),
            "empty-db.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", b""),
            ]),
        );

        let error = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("initialized ai-memory database snapshot"));
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_force_keeps_live_data_when_the_snapshot_has_no_schema() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let snapshot = scratch.path().join("blank.sqlite");
        let conn = rusqlite::Connection::open(&snapshot).unwrap();
        conn.execute_batch("VACUUM").unwrap();
        drop(conn);
        let db = std::fs::read(&snapshot).unwrap();
        assert!(
            !db.is_empty(),
            "the fixture must be a non-empty SQLite file"
        );
        let from = write_tarball(
            scratch.path(),
            "uninitialized-db.tar.gz",
            &gz_tarball(&[("db/memory.sqlite", &db)]),
        );

        let error = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("initialized ai-memory database snapshot"));
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_accepts_an_initialized_snapshot_without_pages() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let db = migrated_sqlite_bytes();
        let from = write_tarball(
            scratch.path(),
            "empty-store.tar.gz",
            &gz_tarball(&[("db/memory.sqlite", &db)]),
        );

        restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap();

        let conn = rusqlite::Connection::open(data.path().join("db/memory.sqlite")).unwrap();
        let pages: i64 = conn
            .query_row("SELECT COUNT(*) FROM pages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(pages, 0);
        assert!(!data.path().join("wiki").exists());
        assert_eq!(
            std::fs::read(data.path().join("config.toml")).unwrap(),
            b"# old config\n"
        );
        assert!(restore_scratch_dirs(data.path()).is_empty());
    }

    #[tokio::test]
    async fn restore_refuses_a_populated_data_dir_without_force() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let from = write_tarball(scratch.path(), "good.tar.gz", &good_archive());

        let err = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            false,
            false,
        )
        .await
        .unwrap_err();

        assert!(
            err.to_string().contains("pass --force"),
            "unexpected error: {err:#}"
        );
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_force_with_config_replaces_the_live_data_and_config() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let from = write_tarball(scratch.path(), "good.tar.gz", &good_archive());

        let outcome = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            true,
        )
        .await
        .unwrap();
        assert_eq!(outcome, ConfigOutcome::Restored);
        assert!(!data.path().join(CONFIG_FROM_BACKUP_FILE).exists());

        assert_eq!(
            std::fs::read(data.path().join("wiki/default/project/notes/new.md")).unwrap(),
            b"new page"
        );
        assert!(
            !data
                .path()
                .join("wiki/default/project/notes/old.md")
                .exists(),
            "the previous wiki must not be merged into the restored one"
        );
        assert_eq!(
            std::fs::read(data.path().join("config.toml")).unwrap(),
            b"# restored config\n"
        );
        assert_eq!(
            std::fs::read(data.path().join("logs/app.log")).unwrap(),
            b"log"
        );
        assert_eq!(
            std::fs::read(data.path().join("raw/segment.jsonl")).unwrap(),
            b"{}"
        );
        let scratch_dirs = restore_scratch_dirs(data.path());
        assert!(
            scratch_dirs.is_empty(),
            "scratch dirs left behind: {scratch_dirs:?}"
        );
        // The swapped-in store is the migrated one and opens cleanly in place.
        drop(Store::open(data.path()).unwrap());
    }

    #[tokio::test]
    async fn restore_rejects_toml_1_1_that_the_config_loader_cannot_read() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let db = migrated_sqlite_bytes();
        let from = write_tarball(
            scratch.path(),
            "inline-table.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", db.as_slice()),
                ("config.toml", b"server = {\n}\n"),
            ]),
        );
        let i18n = ai_memory_core::i18n::Localizer::default();
        let error = restore_data_dir(&i18n, data.path(), &from, true, true)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("the backup's config.toml is not valid TOML"));
        assert_live_data_untouched(data.path());
    }

    #[tokio::test]
    async fn restore_refuses_invalid_toml_only_when_installing_the_archived_config() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let db = migrated_sqlite_bytes();
        let archived = b"llm_headers = [\"archive-config-canary\"\n";
        let from = write_tarball(
            scratch.path(),
            "invalid-config.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", db.as_slice()),
                ("config.toml", archived),
            ]),
        );
        let i18n = ai_memory_core::i18n::Localizer::default();
        let fresh = scratch.path().join("fresh");
        for (target, force, with_config) in
            [(data.path(), true, true), (fresh.as_path(), false, false)]
        {
            let error = restore_data_dir(&i18n, target, &from, force, with_config)
                .await
                .unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("the backup's config.toml is not valid TOML"));
            assert!(!message.contains("archive-config-canary"));
        }
        assert_live_data_untouched(data.path());
        assert!(!fresh.join("wiki").exists());
        assert!(!fresh.join("db").exists());
        assert!(!fresh.join(CONFIG_FILE).exists());
        assert!(restore_scratch_dirs(&fresh).is_empty());

        let outcome = restore_data_dir(&i18n, data.path(), &from, true, false)
            .await
            .unwrap();
        let beside = data.path().join(CONFIG_FROM_BACKUP_FILE);
        assert_eq!(outcome, ConfigOutcome::SavedBeside(beside.clone()));
        assert_eq!(std::fs::read(beside).unwrap(), archived);
        assert_eq!(
            std::fs::read(data.path().join(CONFIG_FILE)).unwrap(),
            b"# old config\n"
        );
        assert_eq!(
            std::fs::read(data.path().join("wiki/default/project/notes/new.md")).unwrap(),
            b"new page"
        );
    }

    /// A backup's config can run commands, so by default the live one stays
    /// and the archived one is saved beside it, owner-only, for review.
    #[tokio::test]
    async fn restore_keeps_a_live_config_and_saves_the_archived_one_beside_it() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let beside = data.path().join(CONFIG_FROM_BACKUP_FILE);
        std::fs::write(&beside, b"# previous archived config\n").unwrap();
        let scratch = tempfile::TempDir::new().unwrap();
        let archived = b"[auto_improve.eval]\nenabled = true\ncommand = [\"/bin/false\"]\n";
        let db = migrated_sqlite_bytes();
        let from = write_tarball(
            scratch.path(),
            "code.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", db.as_slice()),
                ("config.toml", archived),
            ]),
        );

        let outcome = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap();

        assert_eq!(outcome, ConfigOutcome::SavedBeside(beside.clone()));
        assert_eq!(
            std::fs::read(data.path().join("config.toml")).unwrap(),
            b"# old config\n",
            "the live config must not be replaced without --with-config"
        );
        assert_eq!(std::fs::read(&beside).unwrap(), archived);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&beside).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the archived config can hold credentials");
        }
        // The data itself is restored.
        assert_eq!(
            std::fs::read(data.path().join("wiki/default/project/notes/new.md")).unwrap(),
            b"new page"
        );
        assert!(restore_scratch_dirs(data.path()).is_empty());
    }

    #[tokio::test]
    async fn restore_keeps_live_data_when_the_archived_config_cannot_be_saved() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let beside = data.path().join(CONFIG_FROM_BACKUP_FILE);
        std::fs::create_dir(&beside).unwrap();
        let marker = beside.join("keep.txt");
        std::fs::write(&marker, b"operator file").unwrap();
        let scratch = tempfile::TempDir::new().unwrap();
        let from = write_tarball(scratch.path(), "backup.tar.gz", &good_archive());

        let error = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
        )
        .await
        .unwrap_err();

        assert!(format!("{error:#}").contains(CONFIG_FROM_BACKUP_FILE));
        assert_live_data_untouched(data.path());
        assert_eq!(std::fs::read(marker).unwrap(), b"operator file");
    }

    #[tokio::test]
    async fn restore_keeps_the_live_config_when_the_archive_carries_none() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let db = migrated_sqlite_bytes();
        let from = write_tarball(
            scratch.path(),
            "noconfig.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", db.as_slice()),
            ]),
        );

        let outcome = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            true,
        )
        .await
        .unwrap();

        assert_eq!(outcome, ConfigOutcome::NotInArchive);
        assert!(!data.path().join(CONFIG_FROM_BACKUP_FILE).exists());
        assert_eq!(
            std::fs::read(data.path().join("config.toml")).unwrap(),
            b"# old config\n"
        );
        assert_eq!(
            std::fs::read(data.path().join("wiki/default/project/notes/new.md")).unwrap(),
            b"new page"
        );
        assert!(restore_scratch_dirs(data.path()).is_empty());
    }

    /// Every path a restore keeps or leaves out under the wiki's git
    /// directory, including the spellings a case-insensitive or Windows
    /// filesystem resolves to `.git`.
    #[test]
    fn only_git_data_survives_from_the_wiki_git_directory() {
        let file = tar::EntryType::file();
        let dir = tar::EntryType::dir();
        for path in [
            "wiki/default/project/notes/x.md",
            "wiki/default/project/HEAD.md",
            "wiki/default/project/notes/head-of-team.md",
            "wiki/.gitattributes",
            "wiki/.git/HEAD",
            "wiki/.git/index",
            "wiki/.git/packed-refs",
            "wiki/.git/description",
            "wiki/.git/info/exclude",
            "wiki/.git/objects/ab/cdef0123",
            "wiki/.git/objects/pack/pack-1.pack",
            "wiki/.git/refs/heads/main",
            "wiki/.git/logs/HEAD",
            "wiki/.git/logs/refs/heads/main",
            "wiki/.git/refs/tags/v1",
            "wiki/.git/ORIG_HEAD",
        ] {
            assert!(
                wiki_git_entry_kept(Path::new(path), file),
                "{path} was left out"
            );
        }
        for path in ["wiki/.git", "wiki/.git/hooks", "wiki/.git/objects"] {
            assert!(
                wiki_git_entry_kept(Path::new(path), dir),
                "dir {path} was left out"
            );
        }
        for path in [
            "wiki/.git/config",
            "wiki/.git/hooks/post-commit",
            "wiki/.git/hooks/pre-commit.sample",
            "wiki/.git/config.worktree",
            "wiki/.git/commondir",
            "wiki/.git/worktrees/w/config.worktree",
            "wiki/.git/modules/sub/config",
            "wiki/.git/modules/sub/hooks/post-checkout",
            "wiki/.git/info/attributes",
            "wiki/.git/objects/info/alternates",
            "wiki/.git/objects/info/http-alternates",
            "wiki/.git/ai-memory.gitconfig",
            "wiki/.git/fsmonitor.sh",
            "wiki/.git",
            "wiki/sub/.git",
            "wiki/sub/.git/config",
            "wiki/sub/.git/hooks/post-commit",
            "wiki/.GIT/hooks/post-commit",
            "wiki/.Git/config",
            "wiki/.git./hooks/post-commit",
            "wiki/.git /config",
            "wiki/GIT~1/hooks/post-commit",
            "wiki/.GIT/HEAD",
            "wiki/.git::$INDEX_ALLOCATION/config",
            "wiki/default/project/HEAD",
            "wiki/default/project/head",
            "wiki/default/project/HEAD.",
            "wiki/default/project/HEAD::$DATA",
            "wiki/HEAD",
            "wiki/default/project/HE\u{200C}AD",
            "wiki/.g\u{200C}it/config",
            "wiki/GIT~2/commondir",
            "wiki/GIT~2/hooks/pre-commit",
            "wiki/GI7EBA~1/config",
            "wiki/.git/objects/info/ALTERNATES",
            "wiki/.git/objects/info/alternates.",
            "wiki/.git/logs/config",
            "wiki/.git/logs/commondir",
            "wiki/.git/logs/hooks/post-commit",
            "wiki/.git/logs/objects/info/packs",
            "wiki/.git/refs/HEAD",
            "wiki/.git/refs/config",
            "wiki/.git/refs/objects/x",
            "wiki/.git/refs/x/.git/config",
            "wiki/.git/refs/x/.git",
            "wiki/.git/objects/ab/HEAD",
            "wiki/.git/logs/refs/gitdir",
        ] {
            assert!(
                !wiki_git_entry_kept(Path::new(path), file),
                "{path} was kept"
            );
        }
        assert!(!wiki_git_entry_kept(Path::new("wiki/sub/.git"), dir));
        for path in [
            "wiki/.git/logs/objects",
            "wiki/.git/refs/objects",
            "wiki/.git/logs/hooks",
            "wiki/.git/refs/x/.git",
            "wiki/GIT~2",
        ] {
            assert!(
                !wiki_git_entry_kept(Path::new(path), dir),
                "dir {path} was kept"
            );
        }
        for path in ["wiki/.git/logs/refs/heads", "wiki/.git/refs/heads"] {
            assert!(
                wiki_git_entry_kept(Path::new(path), dir),
                "dir {path} was left out"
            );
        }
    }

    #[cfg(unix)]
    fn git(dir: &Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git runs")
    }

    /// Adversarial (GHSA-w734-2f7h-6qcp): a genuine backup with an executable
    /// `post-commit` hook and a `core.fsmonitor` command added to the wiki's
    /// `.git`. After the restore neither runs, on a read-only `git status` or
    /// a `git commit`, while the wiki's history still reads back (control).
    #[cfg(unix)]
    #[tokio::test]
    async fn restore_never_brings_back_wiki_git_hooks_or_config() {
        use std::os::unix::fs::PermissionsExt as _;
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: git is not installed");
            return;
        }
        let work = tempfile::TempDir::new().unwrap();
        let markers = work.path().join("markers");
        std::fs::create_dir(&markers).unwrap();
        let repo = work.path().join("repo");
        std::fs::create_dir_all(repo.join("default/project/notes")).unwrap();
        std::fs::write(repo.join("default/project/notes/new.md"), b"new page").unwrap();
        assert!(git(&repo, &["init", "-q"]).status.success());
        assert!(git(&repo, &["add", "-A"]).status.success());
        let committed = git(
            &repo,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-q",
                "--no-gpg-sign",
                "-m",
                "page",
            ],
        );
        assert!(committed.status.success(), "{committed:?}");
        // The two planted payloads: a hook git runs on commit and a monitor
        // command git runs on a read-only status.
        let hook = repo.join(".git/hooks/post-commit");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\ntouch '{}'\n", markers.join("hook").display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let monitor = markers.join("fsmonitor.sh");
        std::fs::write(
            &monitor,
            format!(
                "#!/bin/sh\ntouch '{}'\n",
                markers.join("fsmonitor").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&monitor, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut config = std::fs::read_to_string(repo.join(".git/config")).unwrap();
        config.push_str(&format!("[core]\n\tfsmonitor = {}\n", monitor.display()));
        std::fs::write(repo.join(".git/config"), config).unwrap();
        // The poisoned repository really runs both before any restore.
        assert!(git(&repo, &["status", "--porcelain"]).status.success());
        assert!(
            markers.join("fsmonitor").exists(),
            "the fixture monitor must fire"
        );
        std::fs::remove_file(markers.join("fsmonitor")).unwrap();
        // A third payload (GHSA-9657-r2vm-25gv): `.git/logs` already holds
        // `refs/`, so a symbolic `HEAD`, an `objects/` and a `config` make it
        // a repository whose own config git reads for any command run there.
        let logs = repo.join(".git/logs");
        std::fs::write(logs.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(logs.join("objects")).unwrap();
        std::fs::write(
            logs.join("config"),
            format!(
                "[core]\n\tbare = false\n\tworktree = .\n\tfsmonitor = {}\n",
                monitor.display()
            ),
        )
        .unwrap();
        let planted = git(&logs, &["config", "--get", "core.fsmonitor"]);
        assert!(
            planted.status.success(),
            "git must read the fixture logs config: {planted:?}"
        );

        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            builder.append_dir_all("wiki", &repo).unwrap();
            let db = migrated_sqlite_bytes();
            let mut header = tar::Header::new_gnu();
            header.set_path("db/memory.sqlite").unwrap();
            header.set_size(db.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append(&header, db.as_slice()).unwrap();
            builder.finish().unwrap();
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, &tar_bytes).unwrap();
        let from = write_tarball(work.path(), "poisoned.tar.gz", &gz.finish().unwrap());

        let data = tempfile::TempDir::new().unwrap();
        restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            false,
            false,
        )
        .await
        .unwrap();
        let wiki = data.path().join("wiki");
        assert!(!wiki.join(".git/hooks/post-commit").exists());
        let restored_config = std::fs::read_to_string(wiki.join(".git/config")).unwrap();
        assert!(!restored_config.contains("fsmonitor"), "{restored_config}");

        assert!(git(&wiki, &["status", "--porcelain"]).status.success());
        assert!(!wiki.join(".git/logs/config").exists());
        assert!(!wiki.join(".git/logs/objects").exists());
        let read_back = git(
            &wiki.join(".git/logs"),
            &["config", "--get", "core.fsmonitor"],
        );
        assert!(!read_back.status.success(), "{read_back:?}");
        let commit = git(
            &wiki,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-q",
                "--no-gpg-sign",
                "--allow-empty",
                "-m",
                "after restore",
            ],
        );
        assert!(commit.status.success(), "{commit:?}");
        assert!(
            !markers.join("fsmonitor").exists(),
            "the restored monitor ran"
        );
        assert!(!markers.join("hook").exists(), "the restored hook ran");
        // Control: the restored history is intact.
        let log = git(&wiki, &["log", "--format=%s"]);
        assert_eq!(
            String::from_utf8_lossy(&log.stdout),
            "after restore\npage\n"
        );
        assert_eq!(
            std::fs::read(wiki.join("default/project/notes/new.md")).unwrap(),
            b"new page"
        );
    }

    /// Adversarial (GHSA-9657-r2vm-25gv): a project folder inside the wiki
    /// laid out as a repository of its own (`HEAD`, `config`, `objects/`,
    /// `refs/`) with a `core.fsmonitor` command. Without its `HEAD` git no
    /// longer treats the restored folder as a repository, so `git status`
    /// there runs nothing, while the folder's pages still restore (control).
    #[cfg(unix)]
    #[tokio::test]
    async fn restore_never_brings_back_a_repository_planted_in_a_wiki_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipping: git is not installed");
            return;
        }
        let work = tempfile::TempDir::new().unwrap();
        let markers = work.path().join("markers");
        std::fs::create_dir(&markers).unwrap();
        let monitor = markers.join("fsmonitor.sh");
        std::fs::write(
            &monitor,
            format!(
                "#!/bin/sh\ntouch '{}'\n",
                markers.join("fsmonitor").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&monitor, std::fs::Permissions::from_mode(0o755)).unwrap();
        let wiki_src = work.path().join("wiki");
        let project = wiki_src.join("default/project");
        std::fs::create_dir_all(project.join("objects/info")).unwrap();
        std::fs::create_dir_all(project.join("refs/heads")).unwrap();
        std::fs::create_dir_all(project.join("notes")).unwrap();
        std::fs::write(project.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::write(
            project.join("config"),
            format!(
                "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n\tfsmonitor = {}\n",
                monitor.display()
            ),
        )
        .unwrap();
        std::fs::write(project.join("objects/info/packs"), b"").unwrap();
        std::fs::write(project.join("refs/heads/.keep"), b"").unwrap();
        std::fs::write(project.join("notes/page.md"), b"a page").unwrap();
        // The planted folder really is a repository that runs the monitor.
        assert!(git(&project, &["status", "--porcelain"]).status.success());
        assert!(
            markers.join("fsmonitor").exists(),
            "the fixture monitor must fire"
        );
        std::fs::remove_file(markers.join("fsmonitor")).unwrap();

        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            builder.append_dir_all("wiki", &wiki_src).unwrap();
            let db = migrated_sqlite_bytes();
            let mut header = tar::Header::new_gnu();
            header.set_path("db/memory.sqlite").unwrap();
            header.set_size(db.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append(&header, db.as_slice()).unwrap();
            builder.finish().unwrap();
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, &tar_bytes).unwrap();
        let from = write_tarball(work.path(), "planted.tar.gz", &gz.finish().unwrap());

        let data = tempfile::TempDir::new().unwrap();
        restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            false,
            false,
        )
        .await
        .unwrap();
        let restored = data.path().join("wiki/default/project");
        assert!(!restored.join("HEAD").exists(), "HEAD was restored");
        let _ = git(&restored, &["status", "--porcelain"]);
        assert!(
            !markers.join("fsmonitor").exists(),
            "the planted monitor ran"
        );
        assert_eq!(
            std::fs::read(restored.join("notes/page.md")).unwrap(),
            b"a page"
        );
    }

    #[tokio::test]
    async fn restore_into_an_empty_data_dir_needs_no_force() {
        let data = tempfile::TempDir::new().unwrap();
        let scratch = tempfile::TempDir::new().unwrap();
        let from = write_tarball(scratch.path(), "good.tar.gz", &good_archive());

        let outcome = restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            false,
            false,
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::read(data.path().join("wiki/default/project/notes/new.md")).unwrap(),
            b"new page"
        );
        assert!(data.path().join("db/memory.sqlite").is_file());
        // With no live config to keep, the archived one is restored in place.
        assert_eq!(outcome, ConfigOutcome::Restored);
        assert_eq!(
            std::fs::read(data.path().join("config.toml")).unwrap(),
            b"# restored config\n"
        );
        assert!(!data.path().join(CONFIG_FROM_BACKUP_FILE).exists());
        assert!(restore_scratch_dirs(data.path()).is_empty());
    }

    /// GHSA-mhmf: a restore must not leave the backup's SQLite database or
    /// `config.toml` — which carry API-key hashes, the token pepper and
    /// provider credentials — group- or world-readable. Extraction drops the
    /// archive's permission bits, so under a normal umask every restored file
    /// would land at `0755`/`0644`; the restore instead locks its own roots
    /// and the two secret files down to the owner. Bites: with the
    /// `restrict_*` calls removed the restored modes carry the umask's
    /// group/other bits and the `& 0o077` assertions fail.
    #[cfg(unix)]
    #[tokio::test]
    async fn restore_locks_restored_secrets_to_the_owner() {
        use std::os::unix::fs::PermissionsExt as _;

        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let owner_only = |p: &Path| {
            assert_eq!(
                mode(p) & 0o077,
                0,
                "{} is group/world accessible: {:o}",
                p.display(),
                mode(p)
            );
        };

        // A data dir the restore creates itself: the root and every
        // secret-bearing path it restores must be owner-only.
        let data = tempfile::TempDir::new().unwrap();
        let root = data.path().join("store");
        let scratch = tempfile::TempDir::new().unwrap();
        let from = write_tarball(scratch.path(), "good.tar.gz", &good_archive());

        restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            &root,
            &from,
            false,
            false,
        )
        .await
        .unwrap();

        owner_only(&root);
        owner_only(&root.join("db"));
        owner_only(&root.join("db/memory.sqlite"));
        owner_only(&root.join("wiki"));
        owner_only(&root.join("config.toml"));
        // Control: the tightening does not break the owner's own access.
        drop(Store::open(&root).unwrap());

        // An existing, possibly shared, data dir: the replaced roots and the
        // installed config are locked, but the operator's own data dir root
        // is left exactly as they set it.
        let shared = tempfile::TempDir::new().unwrap();
        seed_live_data(shared.path());
        std::fs::set_permissions(shared.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
        let from2 = write_tarball(scratch.path(), "good2.tar.gz", &good_archive());

        restore_data_dir(
            &ai_memory_core::i18n::Localizer::default(),
            shared.path(),
            &from2,
            true,
            true,
        )
        .await
        .unwrap();

        owner_only(&shared.path().join("db"));
        owner_only(&shared.path().join("db/memory.sqlite"));
        owner_only(&shared.path().join("wiki"));
        owner_only(&shared.path().join("config.toml"));
        assert_eq!(
            mode(shared.path()),
            0o750,
            "an existing data dir root must not be re-permissioned"
        );
    }

    #[tokio::test]
    async fn legacy_api_key_restore_requires_original_pepper_confirmation() {
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let scratch = tempfile::TempDir::new().unwrap();
        let db = api_key_sqlite_bytes(None).await;
        let from = write_tarball(
            scratch.path(),
            "legacy.tar.gz",
            &gz_tarball(&[("db/memory.sqlite", db.as_slice())]),
        );

        let refused = restore_data_dir_with_legacy_pepper(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
            Some("original-pepper"),
            false,
        )
        .await
        .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("--accept-legacy-api-key-pepper"),
            "unexpected error: {refused:#}"
        );
        assert_live_data_untouched(data.path());

        restore_data_dir_with_legacy_pepper(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
            Some("original-pepper"),
            true,
        )
        .await
        .unwrap();
        let restored = Store::open(data.path()).unwrap();
        let verifier = restored
            .reader
            .api_credential_pepper_verifier()
            .await
            .unwrap()
            .expect("confirmed pepper must be sealed into the restored database");
        assert!(
            ai_memory_store::password::verify_password("original-pepper".into(), verifier)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn restoring_without_archived_config_checks_the_live_pepper_before_swap() {
        let scratch = tempfile::TempDir::new().unwrap();
        let db = api_key_sqlite_bytes(Some("archive-pepper")).await;
        let from = write_tarball(
            scratch.path(),
            "keys-without-config.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", db.as_slice()),
            ]),
        );

        // The flag cannot supply a config the archive does not contain.
        for with_config in [false, true] {
            for live_pepper in [Some("different-live-pepper"), None, Some(" \t")] {
                let data = tempfile::TempDir::new().unwrap();
                seed_live_data(data.path());
                let err = restore_data_dir_with_legacy_pepper(
                    &ai_memory_core::i18n::Localizer::default(),
                    data.path(),
                    &from,
                    true,
                    with_config,
                    live_pepper,
                    false,
                )
                .await
                .unwrap_err();
                let message = err.to_string();
                assert!(message.contains("does not contain config.toml"), "{err:#}");
                assert!(message.contains("[auth].token_pepper"), "{err:#}");
                assert!(!message.contains("--with-config"), "{err:#}");
                assert_live_data_untouched(data.path());
                assert!(!data.path().join(CONFIG_FROM_BACKUP_FILE).exists());
            }

            let data = tempfile::TempDir::new().unwrap();
            seed_live_data(data.path());
            let outcome = restore_data_dir_with_legacy_pepper(
                &ai_memory_core::i18n::Localizer::default(),
                data.path(),
                &from,
                true,
                with_config,
                Some("archive-pepper"),
                false,
            )
            .await
            .unwrap();
            assert_eq!(outcome, ConfigOutcome::NotInArchive);
            assert_eq!(
                std::fs::read(data.path().join("config.toml")).unwrap(),
                b"# old config\n"
            );
            assert_eq!(
                std::fs::read(data.path().join("wiki/default/project/notes/new.md")).unwrap(),
                b"new page"
            );
            assert!(!data.path().join(CONFIG_FROM_BACKUP_FILE).exists());
            assert!(restore_scratch_dirs(data.path()).is_empty());
            let restored = Store::open(data.path()).unwrap();
            assert!(restored.reader.api_credentials_exist().await.unwrap());
        }
    }

    /// #2172: installing the backup's `config.toml` must not swap in API keys
    /// that the next `serve` cannot verify. The pepper that matters is the one
    /// the installed config will supply, not the live one it replaces, and a
    /// refusal must not send the operator back to `--with-config`.
    #[tokio::test]
    async fn installing_an_archived_config_without_the_pepper_is_refused_before_swap() {
        let scratch = tempfile::TempDir::new().unwrap();
        let db = api_key_sqlite_bytes(Some("archive-pepper")).await;
        let from = write_tarball(
            scratch.path(),
            "keys-config-without-pepper.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", db.as_slice()),
                ("config.toml", b"# no token_pepper here\n"),
            ]),
        );

        // Even the right live pepper does not help: it lives in the config
        // that `--with-config` replaces.
        for live_pepper in [Some("archive-pepper"), Some("other-pepper"), None] {
            let data = tempfile::TempDir::new().unwrap();
            seed_live_data(data.path());
            let err = restore_data_dir_with_legacy_pepper(
                &ai_memory_core::i18n::Localizer::default(),
                data.path(),
                &from,
                true,
                true,
                live_pepper,
                false,
            )
            .await
            .unwrap_err();
            let message = err.to_string();
            assert!(message.contains("[auth].token_pepper"), "{err:#}");
            assert!(!message.contains("rerun with --with-config"), "{err:#}");
            assert_live_data_untouched(data.path());
            assert!(restore_scratch_dirs(data.path()).is_empty());
        }
    }

    /// Keeping the live config must not leave a server that refuses to start
    /// on the restored API keys. A pepper mismatch is refused before anything
    /// changes and names `--with-config`; with the flag, or with the
    /// original pepper live, the restore goes through.
    #[tokio::test]
    async fn keeping_the_live_config_requires_its_pepper_to_match_the_restored_keys() {
        let scratch = tempfile::TempDir::new().unwrap();
        let db = api_key_sqlite_bytes(Some("archive-pepper")).await;
        let archived = b"[auth]\ntoken_pepper = \"archive-pepper\"\n";
        let from = write_tarball(
            scratch.path(),
            "keys.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", db.as_slice()),
                ("config.toml", archived),
            ]),
        );

        for live_pepper in [Some("live-pepper"), None] {
            let data = tempfile::TempDir::new().unwrap();
            seed_live_data(data.path());
            let refused = restore_data_dir_with_legacy_pepper(
                &ai_memory_core::i18n::Localizer::default(),
                data.path(),
                &from,
                true,
                false,
                live_pepper,
                false,
            )
            .await
            .unwrap_err();
            assert!(
                refused.to_string().contains("--with-config"),
                "unexpected error: {refused:#}"
            );
            assert_live_data_untouched(data.path());
            assert!(!data.path().join(CONFIG_FROM_BACKUP_FILE).exists());
        }

        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let config_path = data.path().join(CONFIG_FILE);
        std::fs::write(&config_path, b"[auth]\ntoken_pepper = \"live-pepper\"\n").unwrap();
        let config = Config::load_with_runtime_env(
            Some(&config_path),
            Some(data.path().to_path_buf()),
            crate::config::RuntimeEnv::default(),
        )
        .unwrap();
        run(
            &config,
            RestoreArgs {
                from: from.clone(),
                force: true,
                with_config: true,
                accept_legacy_api_key_pepper: false,
                pre_migration_package: false,
            },
            Some(&config_path),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&config_path).unwrap(), archived);

        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let outcome = restore_data_dir_with_legacy_pepper(
            &ai_memory_core::i18n::Localizer::default(),
            data.path(),
            &from,
            true,
            false,
            Some("archive-pepper"),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            ConfigOutcome::SavedBeside(data.path().join(CONFIG_FROM_BACKUP_FILE))
        );
        assert_eq!(
            std::fs::read(data.path().join("config.toml")).unwrap(),
            b"# old config\n"
        );
    }

    #[tokio::test]
    async fn restore_checks_the_pepper_from_the_explicit_config_it_keeps() {
        let scratch = tempfile::TempDir::new().unwrap();
        let db = api_key_sqlite_bytes(Some("archive-pepper")).await;
        let archived = b"[auth]\ntoken_pepper = \"archive-pepper\"\n";
        let from = write_tarball(
            scratch.path(),
            "keys.tar.gz",
            &gz_tarball(&[
                ("wiki/default/project/notes/new.md", b"new page"),
                ("db/memory.sqlite", db.as_slice()),
                ("config.toml", archived),
            ]),
        );
        let data = tempfile::TempDir::new().unwrap();
        seed_live_data(data.path());
        let config_path = scratch.path().join("external.toml");
        let run_restore = |config_bytes: &[u8]| {
            std::fs::write(&config_path, config_bytes).unwrap();
            let config = Config::load_with_runtime_env(
                Some(&config_path),
                Some(data.path().to_path_buf()),
                crate::config::RuntimeEnv::default(),
            )
            .unwrap();
            let args = RestoreArgs {
                from: from.clone(),
                force: true,
                with_config: true,
                accept_legacy_api_key_pepper: false,
                pre_migration_package: false,
            };
            let path = &config_path;
            async move { run(&config, args, Some(path)).await }
        };

        let mismatching_config = b"[auth]\ntoken_pepper = \"other-pepper\"\n";
        let error = run_restore(mismatching_config)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("[auth].token_pepper"), "{error}");
        assert!(error.contains(&display_path(&config_path)), "{error}");
        assert_live_data_untouched(data.path());
        assert_eq!(std::fs::read(&config_path).unwrap(), mismatching_config);

        let matching_config = b"# kept config\n[auth]\ntoken_pepper = \"archive-pepper\"\n";
        run_restore(matching_config).await.unwrap();
        assert_eq!(std::fs::read(&config_path).unwrap(), matching_config);
        assert_eq!(
            std::fs::read(data.path().join(CONFIG_FILE)).unwrap(),
            archived
        );
        assert_eq!(
            std::fs::read(data.path().join("wiki/default/project/notes/new.md")).unwrap(),
            b"new page"
        );
        let restored = Store::open(data.path()).unwrap();
        assert!(restored.reader.api_credentials_exist().await.unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn explicit_config_path_tracks_the_entry_replaced_by_rename() {
        let scratch = tempfile::TempDir::new().unwrap();
        let data_dir = scratch.path().join("data");
        let data_alias = scratch.path().join("alias");
        let external = scratch.path().join("external.toml");
        std::fs::create_dir(&data_dir).unwrap();
        std::fs::write(&external, b"# external config\n").unwrap();
        std::os::unix::fs::symlink(&external, data_dir.join(CONFIG_FILE)).unwrap();
        std::os::unix::fs::symlink(&data_dir, &data_alias).unwrap();

        assert!(explicit_config_is_replaced(
            &data_alias.join(CONFIG_FILE),
            &data_dir
        ));
        assert!(!explicit_config_is_replaced(&external, &data_dir));
    }

    #[tokio::test]
    async fn restore_pre_migration_package_recovers_uncheckpointed_wal_and_skips_non_data_entries()
    {
        // Build a realistic source data dir with wiki, config, non-data files,
        // and a SQLite DB with committed WAL-only rows (autocheckpoint=0 while
        // the writer connection stays open during backup).
        let src = tempfile::TempDir::new().unwrap();
        let store = Store::open(src.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let _proj = store
            .writer
            .get_or_create_project(ws, "okf-proj", None)
            .await
            .unwrap();
        drop(store);

        let wiki_page = src.path().join("wiki/default/okf-proj/notes/pre.md");
        std::fs::create_dir_all(wiki_page.parent().unwrap()).unwrap();
        std::fs::write(&wiki_page, "# Pre-migration note\n").unwrap();
        std::fs::write(src.path().join("config.toml"), "# archived config\n").unwrap();

        // Populate non-data files that a real data dir carries and that
        // `create_pre_migration_backup` archives.
        std::fs::write(src.path().join("auth.json"), "{}\n").unwrap();
        std::fs::create_dir_all(src.path().join("auth-tokens")).unwrap();
        std::fs::write(src.path().join("auth-tokens/bearer"), "secret-token\n").unwrap();
        std::fs::create_dir_all(src.path().join("hooks")).unwrap();
        std::fs::write(src.path().join("hooks/capture.sh"), "#!/bin/sh\n").unwrap();
        std::fs::create_dir_all(src.path().join("hook-spool")).unwrap();
        std::fs::write(src.path().join("hook-spool/pending.json"), "{}\n").unwrap();
        std::fs::create_dir_all(src.path().join("keys")).unwrap();
        std::fs::write(src.path().join("keys/local.key"), "key\n").unwrap();

        // Keep an open WAL writer with autocheckpoint disabled so the new
        // workspace row lives exclusively in `-wal` while `create_pre_migration_backup`
        // archives the data dir (alongside `-shm`).
        let src_db = src.path().join("db/memory.sqlite");
        let writer = rusqlite::Connection::open(&src_db).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        writer
            .execute(
                "INSERT INTO workspaces (id, name, created_at) VALUES (?1, 'wal-only-workspace', '2026-01-01T00:00:00Z')",
                rusqlite::params![ai_memory_core::WorkspaceId::new().as_bytes()],
            )
            .unwrap();
        assert!(
            std::fs::metadata(src.path().join("db/memory.sqlite-wal"))
                .unwrap()
                .len()
                > 0,
            "WAL file must hold the uncheckpointed row"
        );

        let backup_dest = tempfile::TempDir::new().unwrap();
        let receipt = ai_memory_wiki::backup::create_pre_migration_backup(
            src.path(),
            "okf-v0.2-migration",
            Some(backup_dest.path()),
        )
        .unwrap();
        drop(writer);

        // Standard restore (without `--pre-migration-package`) must still reject
        // the full data-dir package.
        let standard_target = tempfile::TempDir::new().unwrap();
        let err = restore_data_dir_with_options(
            &ai_memory_core::i18n::Localizer::default(),
            standard_target.path(),
            &receipt.archive_path,
            true,
            false,
            None,
            None,
            false,
            ArchiveMode::StandardBackup,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("unexpected path"),
            "standard restore must reject pre-migration package: {err:#}"
        );

        // Verify skipped count directly via `unpack_checked_archive_with_mode`.
        {
            let probe_dir = tempfile::TempDir::new().unwrap();
            let file = std::fs::File::open(&receipt.archive_path).unwrap();
            let mut archive = tar::Archive::new(GzDecoder::new(file));
            let summary = unpack_checked_archive_with_mode(
                &mut archive,
                probe_dir.path(),
                ArchiveMode::PreMigrationPackage,
            )
            .unwrap();
            // At least auth.json, auth-tokens/bearer, hooks/capture.sh,
            // hook-spool/pending.json, keys/local.key, and db/memory.sqlite-shm.
            assert!(
                summary.skipped_non_data >= 5,
                "expected non-data entries to be skipped and counted, got {}",
                summary.skipped_non_data
            );
            assert!(probe_dir.path().join("db/memory.sqlite-wal").is_file());
            assert!(!probe_dir.path().join("db/memory.sqlite-shm").exists());
        }

        // Full restore with `--pre-migration-package` must succeed, recover the
        // WAL-only row, restore wiki & config, and skip all non-data files.
        let restored_dir = tempfile::TempDir::new().unwrap();
        let outcome = restore_data_dir_with_options(
            &ai_memory_core::i18n::Localizer::default(),
            restored_dir.path(),
            &receipt.archive_path,
            true,
            false,
            None,
            None,
            false,
            ArchiveMode::PreMigrationPackage,
        )
        .await
        .unwrap();
        assert_eq!(outcome, ConfigOutcome::Restored);
        assert_eq!(
            std::fs::read_to_string(
                restored_dir
                    .path()
                    .join("wiki/default/okf-proj/notes/pre.md")
            )
            .unwrap(),
            "# Pre-migration note\n"
        );
        assert_eq!(
            std::fs::read_to_string(restored_dir.path().join("config.toml")).unwrap(),
            "# archived config\n"
        );
        for skipped in [
            "auth.json",
            "auth-tokens",
            "hooks",
            "hook-spool",
            "keys",
            "pre-migration-backup.json",
        ] {
            assert!(
                !restored_dir.path().join(skipped).exists(),
                "non-data path `{skipped}` must not be restored"
            );
        }

        let restored_store = Store::open(restored_dir.path()).unwrap();
        drop(restored_store);
        let verify_conn =
            rusqlite::Connection::open(restored_dir.path().join("db/memory.sqlite")).unwrap();
        let wal_only_exists: bool = verify_conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM workspaces WHERE name = 'wal-only-workspace')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            wal_only_exists,
            "WAL-only row must survive pre-migration package restore"
        );
    }

    #[test]
    fn restore_pre_migration_package_rejects_hostile_entries_under_skipped_paths() {
        // Path traversal under a skipped prefix must still be rejected.
        for bad_path in ["../auth.json", "hooks/../../escape.sh", "/etc/passwd"] {
            let err = classify_restore_entry(
                Path::new(bad_path),
                tar::EntryType::Regular,
                ArchiveMode::PreMigrationPackage,
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("unsafe path"),
                "expected unsafe path error for `{bad_path}`, got: {err:#}"
            );
        }

        // Symlink and hardlink entries under skipped paths must still be rejected.
        for (skipped_path, entry_type) in [
            ("hooks/evil-link", tar::EntryType::symlink()),
            ("auth-tokens/link", tar::EntryType::hard_link()),
            ("pre-migration-backup.json", tar::EntryType::symlink()),
            ("db/memory.sqlite-shm", tar::EntryType::symlink()),
        ] {
            let bytes = archive_with_entry(skipped_path, entry_type);
            let restore_dir = tempfile::TempDir::new().unwrap();
            let mut archive = tar::Archive::new(bytes.as_slice());
            let err = unpack_checked_archive_with_mode(
                &mut archive,
                restore_dir.path(),
                ArchiveMode::PreMigrationPackage,
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("unsupported link entry"),
                "expected link rejection for `{skipped_path}`, got: {err:#}"
            );
        }

        // Unsupported entry types (e.g. FIFO) under skipped paths must be rejected.
        let fifo_bytes = archive_with_entry("keys/evil-fifo", tar::EntryType::Fifo);
        let restore_dir = tempfile::TempDir::new().unwrap();
        let mut archive = tar::Archive::new(fifo_bytes.as_slice());
        let err = unpack_checked_archive_with_mode(
            &mut archive,
            restore_dir.path(),
            ArchiveMode::PreMigrationPackage,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("unsupported entry type"),
            "expected entry type rejection for FIFO under skipped path, got: {err:#}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn restrict_staged_tree_restricts_sqlite_wal_permissions() {
        use std::os::unix::fs::PermissionsExt as _;

        let staging = tempfile::TempDir::new().unwrap();
        let db_dir = staging.path().join("db");
        std::fs::create_dir(&db_dir).unwrap();
        let db = db_dir.join("memory.sqlite");
        let wal = db_dir.join("memory.sqlite-wal");
        std::fs::write(&db, b"db").unwrap();
        std::fs::write(&wal, b"wal").unwrap();
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o644)).unwrap();

        restrict_staged_tree(staging.path()).unwrap();

        assert_eq!(
            std::fs::metadata(&db).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&wal).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
