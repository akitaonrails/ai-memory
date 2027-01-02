//! `ai-memory restore-agents` - restore host agent assets from a bounded archive.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use ai_memory_core::agent_backup::{
    AGENT_BACKUP_SCHEMA_VERSION, AgentAssetScope, AgentBackupEntry, AgentBackupManifest,
};
use ai_memory_core::ids::AgentKind;
use ai_memory_core::lower_hex;
use anyhow::{Context as _, Result, anyhow, bail};
use flate2::read::GzDecoder;
use sha2::{Digest as _, Sha256};
use tar::Archive;
use tracing::info;

use crate::cli::{AgentBackupScope, McpClient, RestoreAgentsArgs};
use crate::commands::backup_agents::{
    MAX_ARCHIVE_ENTRIES, MAX_ASSET_BYTES, MAX_MANIFEST_BYTES, checked_archive_payload_size,
    matches_agent_filter,
};
use crate::commands::path_util::{
    agent_config_home, claude_config_dir, devin_user_config_dir_in, home_dir,
};
use crate::config::{Config, RuntimeEnv};

const MAX_TAR_PADDING_BYTES: u64 = 1024 * 1024;

#[derive(Debug)]
struct StagedAsset {
    path: PathBuf,
    size: u64,
    sha256: String,
}

#[derive(Debug)]
struct PlannedRestore<'a> {
    entry: &'a AgentBackupEntry,
    target_path: PathBuf,
    staged: &'a StagedAsset,
    exists: bool,
}

#[derive(Debug)]
struct AppliedRestore {
    target_path: PathBuf,
    backup_path: Option<PathBuf>,
    original_mode: Option<u32>,
}

/// Run the `restore-agents` subcommand.
///
/// # Errors
/// Returns an error when the archive is malformed, over budget, incomplete,
/// inconsistent with its manifest, or cannot be restored safely.
pub fn run(config: &Config, args: RestoreAgentsArgs) -> Result<()> {
    let i18n = &config.i18n;
    let home = home_dir().context(i18n.text("cli-backup-agents-locating-user-home-directory"))?;
    let cwd = std::env::current_dir()
        .context(i18n.text("cli-backup-agents-locating-current-working-directory"))?;

    if !args.from.is_file() {
        bail!(
            "{}",
            i18n.format(
                "cli-restore-agents-backup-archive-not-found-at",
                &[("value0", format!("{}", args.from.display()))]
            )
        );
    }

    let staging = tempfile::tempdir()
        .context(i18n.text("cli-restore-agents-creating-restore-staging-directory"))?;
    let (manifest_raw, files_by_path) = stage_archive(&args.from, staging.path())?;
    let manifest: AgentBackupManifest = serde_json::from_slice(&manifest_raw)
        .context(i18n.text("cli-restore-agents-parsing-agent-backup-manifest"))?;
    if manifest.version == 0 || manifest.version > AGENT_BACKUP_SCHEMA_VERSION {
        bail!(
            "{}",
            i18n.format(
                "cli-restore-agents-archive-manifest-schema-version-is-not-supported-supported-1",
                &[
                    ("value0", format!("{}", manifest.version)),
                    ("value1", format!("{}", AGENT_BACKUP_SCHEMA_VERSION))
                ]
            )
        );
    }

    let agent_homes = AgentHomes::from_env(&config.runtime_env, &home);
    let overrides = agent_homes.overrides();
    let mut archive_paths = HashSet::with_capacity(manifest.entries.len());
    let mut target_paths = HashSet::with_capacity(manifest.entries.len());
    let mut planned = Vec::new();
    let mut identical_count = 0;

    for entry in &manifest.entries {
        validate_archive_path(&entry.archive_path)?;
        validate_target_relative(entry.scope, &entry.target_relative)?;
        if !archive_paths.insert(entry.archive_path.clone()) {
            bail!(
                "{}",
                i18n.format(
                    "cli-restore-agents-archive-manifest-contains-duplicate-asset-path",
                    &[("value0", format!("{:?}", entry.archive_path))]
                )
            );
        }

        let staged = files_by_path.get(&entry.archive_path).ok_or_else(|| {
            anyhow!(
                "{}",
                i18n.format(
                    "cli-restore-agents-archive-manifest-references-missing-asset",
                    &[("value0", format!("{:?}", entry.archive_path))]
                )
            )
        })?;
        let expected_sha = entry.sha256.as_deref().ok_or_else(|| {
            anyhow!(
                "{}",
                i18n.format(
                    "cli-restore-agents-archive-asset-is-missing-its-required-sha-256-checksum",
                    &[("value0", format!("{:?}", entry.archive_path))]
                )
            )
        })?;
        validate_sha256(expected_sha, &entry.archive_path)?;
        if !staged.sha256.eq_ignore_ascii_case(expected_sha) {
            bail!(
                "{}",
                i18n.format(
                    "cli-restore-agents-sha-256-integrity-mismatch-for-asset-expected-got",
                    &[
                        ("value0", entry.archive_path.to_string()),
                        ("value1", expected_sha.to_string()),
                        ("value2", staged.sha256.to_string())
                    ]
                )
            );
        }
        if entry.mode.is_some_and(|mode| mode > 0o777) {
            bail!(
                "{}",
                i18n.format(
                    "cli-restore-agents-archive-asset-has-unsafe-permission-bits-o",
                    &[
                        ("value0", format!("{:?}", entry.archive_path)),
                        ("value1", format!("{:o}", entry.mode.unwrap_or_default()))
                    ]
                )
            );
        }

        let (base, target_path) = resolve_target(entry, &home, &cwd, overrides)?;
        if !target_paths.insert(target_path.clone()) {
            bail!(
                "{}",
                i18n.format(
                    "cli-restore-agents-archive-manifest-maps-more-than-one-asset-to",
                    &[("value0", format!("{}", target_path.display()))]
                )
            );
        }
        reject_symlinked_target(&base, &target_path)?;

        let matches_agent = args
            .agents
            .as_ref()
            .is_none_or(|filter| matches_agent_filter(entry.agent, filter));
        let matches_scope = match args.scope {
            AgentBackupScope::Both => true,
            AgentBackupScope::Global => entry.scope == AgentAssetScope::Global,
            AgentBackupScope::Project => entry.scope == AgentAssetScope::Project,
        };
        if !matches_agent || !matches_scope {
            continue;
        }

        let exists = match fs::symlink_metadata(&target_path) {
            Ok(metadata) if metadata.file_type().is_file() => true,
            Ok(_) => bail!(
                "{}",
                i18n.format(
                    "cli-restore-agents-refusing-to-replace-non-file-destination",
                    &[("value0", format!("{}", target_path.display()))]
                )
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                return Err(error).with_context(|| format!("inspecting {}", target_path.display()));
            }
        };
        let identical = exists
            && files_have_same_digest(&target_path, staged)?
            && entry
                .mode
                .zip(portable_mode(&target_path)?)
                .is_none_or(|(expected, actual)| expected == actual);
        if identical {
            identical_count += 1;
        } else {
            planned.push(PlannedRestore {
                entry,
                target_path,
                staged,
                exists,
            });
        }
    }

    for archive_path in files_by_path.keys() {
        if !archive_paths.contains(archive_path) {
            bail!(
                "{}",
                i18n.format(
                    "cli-restore-agents-archive-contains-unmanifested-asset",
                    &[("value0", format!("{:?}", archive_path))]
                )
            );
        }
    }

    if planned.is_empty() {
        if identical_count > 0 {
            println!(
                "{}", i18n.format("cli-restore-agents-all-identical-count-selected-assets-are-already-identical-on-host-nothing-to", &[("value0", format!("{}", identical_count))]));
        } else {
            println!("{}", i18n.text("cli-restore-agents-no-archive-assets-matched-the-selected-agent-and-scope-filters"));
        }
        return Ok(());
    }

    let any_sanitized = manifest.sanitized || manifest.entries.iter().any(|entry| entry.sanitized);
    if !args.apply {
        print_dry_run(i18n, &planned, identical_count, any_sanitized);
        return Ok(());
    }

    let summary = apply_planned(i18n, &planned, args.force)?;
    info!(
        created = summary.created,
        updated = summary.updated,
        identical_count,
        skipped_existing = summary.skipped_existing,
        "restored agent assets"
    );
    println!(
        "{}",
        i18n.format(
            "cli-restore-agents-restoration-complete-created-updated-identical-skipped-existing",
            &[
                ("value0", format!("{}", summary.created)),
                ("value1", format!("{}", summary.updated)),
                ("value2", format!("{}", identical_count)),
                ("value3", format!("{}", summary.skipped_existing))
            ]
        )
    );
    if any_sanitized {
        eprintln!(
            "{}", i18n.text("cli-restore-agents-note-this-archive-contains-sanitized-configurations-restored-mcp-configs-may"));
    }
    Ok(())
}

fn stage_archive(src: &Path, staging: &Path) -> Result<(Vec<u8>, HashMap<String, StagedAsset>)> {
    let file = File::open(src).with_context(|| format!("opening archive at {}", src.display()))?;
    let mut archive = Archive::new(GzDecoder::new(file));
    let mut files_by_path = HashMap::new();
    let mut manifest_bytes = None;
    let mut total_bytes = 0_u64;

    for (index, entry) in archive.entries()?.enumerate() {
        if index >= MAX_ARCHIVE_ENTRIES {
            bail!("archive contains more than {MAX_ARCHIVE_ENTRIES} entries");
        }
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            bail!("archive entry {} is not a regular file", index + 1);
        }
        let path = entry
            .path()?
            .to_str()
            .context("archive contains a non-UTF-8 path")?
            .to_owned();
        validate_archive_path(&path)?;
        let size = entry.size();
        let limit = if path == "manifest.json" {
            MAX_MANIFEST_BYTES
        } else {
            MAX_ASSET_BYTES
        };
        if size > limit {
            bail!("archive entry {:?} exceeds the {} byte limit", path, limit);
        }
        total_bytes = checked_archive_payload_size(total_bytes, size)?;

        if path == "manifest.json" {
            if manifest_bytes.is_some() {
                bail!("archive contains more than one manifest.json");
            }
            let mut bytes = Vec::with_capacity(size as usize);
            entry.read_to_end(&mut bytes)?;
            manifest_bytes = Some(bytes);
            continue;
        }
        if files_by_path.contains_key(&path) {
            bail!("archive contains duplicate asset path {:?}", path);
        }
        let staged_path = staging.join(format!("asset-{index:05}"));
        let mut output = File::create(&staged_path)
            .with_context(|| format!("staging archive entry {:?}", path))?;
        let mut hasher = Sha256::new();
        let mut copied = 0_u64;
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            copied += read as u64;
            if copied > limit {
                bail!("archive entry {:?} exceeds the {} byte limit", path, limit);
            }
            hasher.update(&buffer[..read]);
            output.write_all(&buffer[..read])?;
        }
        if copied != size {
            bail!(
                "archive entry {:?} declared {size} bytes but yielded {copied}",
                path
            );
        }
        files_by_path.insert(
            path,
            StagedAsset {
                path: staged_path,
                size,
                sha256: lower_hex(hasher.finalize()),
            },
        );
    }

    // The tar reader stops at its first zero block. Read through the gzip
    // trailer without allowing an unbounded expansion after that block.
    let padding = io::copy(
        &mut archive.into_inner().take(MAX_TAR_PADDING_BYTES + 1),
        &mut io::sink(),
    )
    .with_context(|| format!("verifying gzip stream in {}", src.display()))?;
    if padding > MAX_TAR_PADDING_BYTES {
        bail!("archive has more than {MAX_TAR_PADDING_BYTES} bytes after the tar end marker");
    }

    Ok((
        manifest_bytes
            .ok_or_else(|| anyhow!("archive at {} is missing manifest.json", src.display()))?,
        files_by_path,
    ))
}

/// Relocated agent homes on the receiving machine, read once from the
/// environment `Config::load` captured (invariant #1).
pub(super) struct AgentHomes {
    claude: Option<PathBuf>,
    codex: Option<PathBuf>,
    copilot: Option<PathBuf>,
    devin: Option<PathBuf>,
    gemini: Option<PathBuf>,
    grok: Option<PathBuf>,
    hermes: Option<PathBuf>,
    junie: Option<PathBuf>,
    kimi: Option<PathBuf>,
    kiro: Option<PathBuf>,
    qwen: Option<PathBuf>,
    mcode: Option<PathBuf>,
}

impl AgentHomes {
    pub(super) fn from_env(env: &RuntimeEnv, home: &Path) -> Self {
        Self {
            claude: claude_config_dir(env.var_os("CLAUDE_CONFIG_DIR")),
            codex: agent_config_home(env.var_os("CODEX_HOME")),
            copilot: agent_config_home(env.var_os("COPILOT_HOME")),
            // Only Windows moves Devin's user config, to %APPDATA%\devin;
            // elsewhere the archived `.config/devin/` entries already land
            // under the home.
            devin: devin_user_config_dir_in(env.var_os("APPDATA"), None, cfg!(windows)),
            gemini: agent_config_home(env.var_os("GEMINI_CLI_HOME")),
            grok: agent_config_home(env.var_os("GROK_HOME")),
            hermes: crate::commands::path_util::hermes_home(env, Some(home)),
            junie: agent_config_home(env.var_os("JUNIE_HOME")),
            kimi: agent_config_home(env.var_os("KIMI_CODE_HOME")),
            kiro: agent_config_home(env.var_os("KIRO_HOME")),
            qwen: agent_config_home(env.var_os("QWEN_HOME")),
            mcode: agent_config_home(
                env.var_os(crate::commands::install_mcp::MINIMAX_DATA_DIR_ENV),
            ),
        }
    }

    pub(super) fn overrides(&self) -> TargetOverrides<'_> {
        TargetOverrides {
            claude: self.claude.as_deref(),
            codex: self.codex.as_deref(),
            copilot: self.copilot.as_deref(),
            devin: self.devin.as_deref(),
            gemini: self.gemini.as_deref(),
            grok: self.grok.as_deref(),
            hermes: self.hermes.as_deref(),
            junie: self.junie.as_deref(),
            kimi: self.kimi.as_deref(),
            kiro: self.kiro.as_deref(),
            qwen: self.qwen.as_deref(),
            mcode: self.mcode.as_deref(),
        }
    }
}

/// Agent homes moved by environment variables, read once per restore.
#[derive(Clone, Copy)]
pub(super) struct TargetOverrides<'a> {
    /// `CLAUDE_CONFIG_DIR`.
    claude: Option<&'a Path>,
    /// `CODEX_HOME`.
    codex: Option<&'a Path>,
    /// `COPILOT_HOME`.
    copilot: Option<&'a Path>,
    /// `%APPDATA%\devin`, Devin's user config root on Windows.
    devin: Option<&'a Path>,
    /// `GEMINI_CLI_HOME`.
    gemini: Option<&'a Path>,
    /// `GROK_HOME`.
    grok: Option<&'a Path>,
    /// `HERMES_HOME` or the receiving platform's Hermes home.
    hermes: Option<&'a Path>,
    /// `JUNIE_HOME`.
    junie: Option<&'a Path>,
    /// `KIMI_CODE_HOME`.
    kimi: Option<&'a Path>,
    /// `KIRO_HOME`.
    kiro: Option<&'a Path>,
    /// `QWEN_HOME`.
    qwen: Option<&'a Path>,
    /// `MINIMAX_DATA_DIR`.
    mcode: Option<&'a Path>,
}

pub(super) fn resolve_target(
    entry: &AgentBackupEntry,
    home: &Path,
    cwd: &Path,
    overrides: TargetOverrides<'_>,
) -> Result<(PathBuf, PathBuf)> {
    if entry.scope == AgentAssetScope::Project {
        return Ok((cwd.to_path_buf(), cwd.join(&entry.target_relative)));
    }
    if entry.agent == AgentKind::ClaudeDesktop {
        if entry.target_relative != ".claude/claude_desktop_config.json" {
            bail!(
                "Claude Desktop asset has unexpected destination {:?}",
                entry.target_relative
            );
        }
        let target = crate::commands::install_mcp::mcp_config_path(McpClient::ClaudeDesktop)?;
        let base = target
            .parent()
            .context("Claude Desktop config path has no parent directory")?
            .to_path_buf();
        return Ok((base, target));
    }
    if entry.agent == AgentKind::KimiCode
        && let Some(relative) = entry.target_relative.strip_prefix(".kimi-code/")
        && let Some(custom_dir) = overrides.kimi
    {
        let base = cwd.join(custom_dir);
        let target = base.join(relative);
        return Ok((base, target));
    }
    if entry.agent == AgentKind::OpenCode
        && let Some(relative) = entry.target_relative.strip_prefix(".config/opencode/")
    {
        let config = crate::commands::install_mcp::mcp_config_path(McpClient::OpenCode)?;
        let base = config
            .parent()
            .context("OpenCode config path has no parent directory")?
            .to_path_buf();
        return Ok((base.clone(), base.join(relative)));
    }
    if entry.agent == AgentKind::ClaudeCode
        && let Some(custom_dir) = overrides.claude
    {
        if entry.target_relative == ".claude.json" {
            return Ok((custom_dir.to_path_buf(), custom_dir.join(".claude.json")));
        }
        if let Some(relative) = entry.target_relative.strip_prefix(".claude/") {
            return Ok((custom_dir.to_path_buf(), custom_dir.join(relative)));
        }
    }
    if entry.agent == AgentKind::Codex
        && let Some(custom_dir) = overrides.codex
        && let Some(relative) = entry.target_relative.strip_prefix(".codex/")
    {
        return Ok((custom_dir.to_path_buf(), custom_dir.join(relative)));
    }
    if entry.agent == AgentKind::CopilotCli
        && let Some(custom_dir) = overrides.copilot
        && let Some(relative) = entry.target_relative.strip_prefix(".copilot/")
    {
        return Ok((custom_dir.to_path_buf(), custom_dir.join(relative)));
    }
    if entry.agent == AgentKind::Devin
        && let Some(custom_dir) = overrides.devin
        && let Some(relative) = entry.target_relative.strip_prefix(".config/devin/")
    {
        return Ok((custom_dir.to_path_buf(), custom_dir.join(relative)));
    }
    if entry.agent == AgentKind::GeminiCli
        && let Some(custom_dir) = overrides.gemini
        && entry.target_relative.starts_with(".gemini/")
    {
        return Ok((
            custom_dir.to_path_buf(),
            custom_dir.join(&entry.target_relative),
        ));
    }
    if entry.agent == AgentKind::Grok
        && let Some(custom_dir) = overrides.grok
        && let Some(relative) = entry.target_relative.strip_prefix(".grok/")
    {
        return Ok((custom_dir.to_path_buf(), custom_dir.join(relative)));
    }
    if entry.agent == AgentKind::Hermes
        && let Some(dir) = overrides.hermes
        && let Some(relative) = entry.target_relative.strip_prefix(".hermes/")
    {
        return Ok((dir.to_path_buf(), dir.join(relative)));
    }
    if entry.agent == AgentKind::Junie
        && let Some(custom_dir) = overrides.junie
        && let Some(relative) = entry.target_relative.strip_prefix(".junie/")
    {
        return Ok((custom_dir.to_path_buf(), custom_dir.join(relative)));
    }
    if entry.agent == AgentKind::KiroCli
        && let Some(custom_dir) = overrides.kiro
        && let Some(relative) = entry.target_relative.strip_prefix(".kiro/")
    {
        return Ok((custom_dir.to_path_buf(), custom_dir.join(relative)));
    }
    if entry.agent == AgentKind::QwenCode
        && let Some(custom_dir) = overrides.qwen
        && let Some(relative) = entry.target_relative.strip_prefix(".qwen/")
    {
        return Ok((custom_dir.to_path_buf(), custom_dir.join(relative)));
    }
    if entry.agent == AgentKind::MinimaxCode
        && let Some(custom_dir) = overrides.mcode
        && let Some(relative) = entry.target_relative.strip_prefix(".minimax/")
    {
        return Ok((custom_dir.to_path_buf(), custom_dir.join(relative)));
    }
    Ok((home.to_path_buf(), home.join(&entry.target_relative)))
}

fn reject_symlinked_target(base: &Path, target: &Path) -> Result<()> {
    let relative = target.strip_prefix(base).with_context(|| {
        format!(
            "restore destination {} escaped its approved base {}",
            target.display(),
            base.display()
        )
    })?;
    let mut current = base.to_path_buf();
    for component in relative.components() {
        let Component::Normal(component) = component else {
            bail!("restore destination contains a non-normal path component");
        };
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!(
                    "refusing to restore through symlinked path {}",
                    current.display()
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("inspecting {}", current.display()));
            }
        }
    }
    Ok(())
}

fn files_have_same_digest(path: &Path, staged: &StagedAsset) -> Result<bool> {
    if fs::metadata(path)?.len() != staged.size {
        return Ok(false);
    }
    Ok(hash_file(path)? == staged.sha256)
}

fn hash_file(path: &Path) -> Result<String> {
    let mut input = File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(lower_hex(hasher.finalize()))
}

#[derive(Debug, Default)]
struct RestoreSummary {
    created: usize,
    updated: usize,
    skipped_existing: usize,
}

fn apply_planned(
    i18n: &ai_memory_core::i18n::Localizer,
    planned: &[PlannedRestore<'_>],
    force: bool,
) -> Result<RestoreSummary> {
    let mut summary = RestoreSummary::default();
    let mut applied = Vec::new();

    for item in planned {
        if item.exists && !force {
            println!(
                "{}",
                i18n.format(
                    "cli-restore-agents-skip-already-exists-pass-force-to-overwrite",
                    &[("value0", format!("{}", item.target_path.display()))]
                )
            );
            summary.skipped_existing += 1;
            continue;
        }
        let result = apply_one(item, &mut applied);
        if let Err(error) = result {
            let rollback_errors = rollback_applied(&applied);
            if rollback_errors.is_empty() {
                return Err(error).context(format!(
                    "restoration failed after {} write(s); earlier writes were rolled back",
                    applied.len()
                ));
            }
            return Err(error).context(format!(
                "restoration failed and rollback was incomplete: {}",
                rollback_errors.join("; ")
            ));
        }
        if item.exists {
            println!(
                "{}",
                i18n.format(
                    "cli-restore-agents-updated",
                    &[("value0", format!("{}", item.target_path.display()))]
                )
            );
            summary.updated += 1;
        } else {
            println!(
                "{}",
                i18n.format(
                    "cli-restore-agents-created",
                    &[("value0", format!("{}", item.target_path.display()))]
                )
            );
            summary.created += 1;
        }
    }
    Ok(summary)
}

fn apply_one(item: &PlannedRestore<'_>, applied: &mut Vec<AppliedRestore>) -> Result<()> {
    if let Some(parent) = item.target_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating parent dir {}", parent.display()))?;
    }
    let original_mode = portable_mode(&item.target_path)?;
    let backup_path = if item.exists {
        let backup = unique_backup_path(&item.target_path)?;
        fs::copy(&item.target_path, &backup).with_context(|| {
            format!(
                "backing up {} to {}",
                item.target_path.display(),
                backup.display()
            )
        })?;
        Some(backup)
    } else {
        None
    };
    applied.push(AppliedRestore {
        target_path: item.target_path.clone(),
        backup_path,
        original_mode,
    });

    let content = fs::read(&item.staged.path)
        .with_context(|| format!("reading staged asset {}", item.entry.archive_path))?;
    ai_memory_wiki::write_atomic(&item.target_path, &content)
        .with_context(|| format!("writing {}", item.target_path.display()))?;
    set_portable_mode(&item.target_path, item.entry.mode)?;
    Ok(())
}

fn rollback_applied(applied: &[AppliedRestore]) -> Vec<String> {
    let mut errors = Vec::new();
    for item in applied.iter().rev() {
        let result = if let Some(backup) = &item.backup_path {
            fs::read(backup)
                .with_context(|| format!("reading rollback copy {}", backup.display()))
                .and_then(|content| {
                    ai_memory_wiki::write_atomic(&item.target_path, &content)
                        .with_context(|| format!("restoring {}", item.target_path.display()))
                })
                .and_then(|_| set_portable_mode(&item.target_path, item.original_mode))
        } else {
            fs::remove_file(&item.target_path)
                .with_context(|| format!("removing {}", item.target_path.display()))
        };
        if let Err(error) = result {
            errors.push(format!("{}: {error:#}", item.target_path.display()));
        }
    }
    errors
}

fn unique_backup_path(target: &Path) -> Result<PathBuf> {
    let stamp = jiff::Timestamp::now().as_microsecond();
    for suffix in 0_u32..=u32::MAX {
        let mut name = target.as_os_str().to_owned();
        name.push(if suffix == 0 {
            format!(".bak-{stamp}")
        } else {
            format!(".bak-{stamp}-{suffix}")
        });
        let candidate = PathBuf::from(name);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    bail!(
        "could not allocate a unique backup path beside {}",
        target.display()
    )
}

fn portable_mode(path: &Path) -> Result<Option<u32>> {
    if !path.exists() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        Ok(Some(fs::metadata(path)?.permissions().mode() & 0o777))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(None)
    }
}

fn set_portable_mode(path: &Path, mode: Option<u32>) -> Result<()> {
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))
            .with_context(|| format!("restoring permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

fn print_dry_run(
    i18n: &ai_memory_core::i18n::Localizer,
    planned: &[PlannedRestore<'_>],
    identical_count: usize,
    any_sanitized: bool,
) {
    println!(
        "{}",
        i18n.text("cli-restore-agents-restore-preview-dry-run-pass-apply-to-execute")
    );
    for item in planned {
        let status = if item.exists {
            "[OVERWRITE]"
        } else {
            "[CREATE]"
        };
        println!(
            "{}",
            i18n.format(
                "cli-restore-agents-asset-row",
                &[
                    ("value0", format!("{:<12}", status)),
                    ("value1", item.entry.agent.as_str().to_string()),
                    ("value2", item.entry.asset_kind.label().to_string()),
                    ("value3", format!("{}", item.staged.size)),
                    ("value4", format!("{}", item.target_path.display()))
                ]
            )
        );
    }
    if identical_count > 0 {
        println!(
            "{}",
            i18n.format(
                "cli-restore-agents-skipped-identical-count-identical-files",
                &[("value0", format!("{}", identical_count))]
            )
        );
    }
    if any_sanitized {
        println!("{}", i18n.text("cli-restore-agents-note-archive-contains-sanitized-configurations-with-redacted-credentials"));
    }
    println!(
        "{}", i18n.text("cli-restore-agents-review-the-archive-source-and-listed-destinations-skills-plugins-and-instruc"));
}

fn validate_sha256(value: &str, archive_path: &str) -> Result<()> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!(
            "archive asset {:?} has a malformed SHA-256 checksum",
            archive_path
        );
    }
    Ok(())
}

fn validate_archive_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains('\\')
        || path.contains('\0')
        || (path.len() >= 2 && path.as_bytes()[1] == b':')
        || path
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
    {
        bail!("malformed or dangerous archive path: {:?}", path);
    }
    Ok(())
}

pub(super) fn validate_target_relative(scope: AgentAssetScope, rel_path: &str) -> Result<()> {
    validate_archive_path(rel_path)?;
    if !Path::new(rel_path)
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        bail!(
            "target relative path contains non-normal components: {:?}",
            rel_path
        );
    }

    match scope {
        AgentAssetScope::Global => {
            const PREFIXES: &[&str] = &[
                ".claude/",
                ".codex/",
                ".agents/",
                ".gemini/",
                ".cursor/",
                ".config/opencode/",
                ".config/devin/",
                ".devin/",
                ".grok/",
                ".kiro/",
                ".openclaw/",
                ".commandcode/",
                ".kimi/",
                ".kimi-code/skills/",
                ".qwen/",
                ".qoder/",
                ".minimax/",
                ".junie/",
                ".copilot/skills/",
                ".hermes/skills/",
                ".workbuddy/skills/",
            ];
            let allowed = matches!(
                rel_path,
                ".claude.json" | ".kimi-code/mcp.json" | ".kimi-code/config.toml"
            ) || PREFIXES.iter().any(|prefix| rel_path.starts_with(prefix));
            if !allowed {
                bail!(
                    "refusing to restore global asset to unauthorized path: {:?}",
                    rel_path
                );
            }
        }
        AgentAssetScope::Project => {
            const EXACT: &[&str] = &[
                "CLAUDE.md",
                "AGENTS.md",
                "GEMINI.md",
                "QWEN.md",
                ".cursorrules",
                "opencode.json",
                "opencode.jsonc",
                ".vscode/mcp.json",
                ".cursor/mcp.json",
                ".grok/config.toml",
                ".junie/AGENTS.md",
                ".junie/mcp/mcp.json",
            ];
            const PREFIXES: &[&str] = &[
                ".claude/skills/",
                ".agents/skills/",
                ".cursor/rules/",
                ".gemini/skills/",
                ".devin/skills/",
                ".grok/skills/",
                ".github/skills/",
                ".hermes/skills/",
                ".workbuddy/skills/",
                ".junie/skills/",
                ".junie/rules/",
            ];
            let allowed = EXACT.contains(&rel_path)
                || PREFIXES.iter().any(|prefix| rel_path.starts_with(prefix));
            if !allowed {
                bail!(
                    "refusing to restore project asset to unauthorized path: {:?}",
                    rel_path
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Restore must relocate Kimi Code entries from the captured environment,
    /// not the live process (invariant 1): an injected `KIMI_CODE_HOME`
    /// decides the target, and without it the entry lands under the home.
    #[test]
    fn kimi_code_home_comes_from_the_captured_environment() {
        let home = Path::new("/home/user");
        let cwd = Path::new("/work");
        let entry = AgentBackupEntry {
            agent: AgentKind::KimiCode,
            asset_kind: ai_memory_core::agent_backup::AgentAssetKind::McpConfig,
            scope: AgentAssetScope::Global,
            archive_path: "kimi-code/config.toml".to_string(),
            target_relative: ".kimi-code/config.toml".to_string(),
            sanitized: false,
            sha256: None,
            mode: None,
        };
        let env = crate::config::RuntimeEnv::with_process_env_for_tests(&[(
            "KIMI_CODE_HOME",
            "/injected/kimi",
        )]);
        let homes = AgentHomes::from_env(&env, home);
        let (base, target) = resolve_target(&entry, home, cwd, homes.overrides()).unwrap();
        assert_eq!(base, Path::new("/injected/kimi"));
        assert_eq!(target, Path::new("/injected/kimi/config.toml"));

        let mut unset = homes;
        unset.kimi = None;
        let (_, target) = resolve_target(&entry, home, cwd, unset.overrides()).unwrap();
        assert_eq!(target, home.join(".kimi-code/config.toml"));
    }

    #[test]
    fn stage_archive_checks_the_gzip_trailer() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("assets.tar.gz");
        let manifest = b"{}";
        let make_archive = |padding| {
            let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(manifest.len() as u64);
            header.set_mode(0o600);
            header.set_cksum();
            archive
                .append_data(&mut header, "manifest.json", manifest.as_slice())
                .unwrap();
            let mut encoder = archive.into_inner().unwrap();
            io::copy(&mut io::repeat(0).take(padding), &mut encoder).unwrap();
            encoder.finish().unwrap()
        };

        let bytes = make_archive(0);
        for valid in [&bytes, &make_archive(8 * 1024)] {
            fs::write(&source, valid).unwrap();
            let (staged_manifest, _) = stage_archive(&source, root.path()).unwrap();
            assert_eq!(staged_manifest, manifest);
        }

        let trailer = bytes.len() - 8;
        let mut invalid_crc = bytes.clone();
        invalid_crc[trailer] ^= 1;
        for invalid in [&bytes[..trailer], invalid_crc.as_slice()] {
            fs::write(&source, invalid).unwrap();
            let error = stage_archive(&source, root.path()).unwrap_err();
            assert!(
                error.to_string().contains("verifying gzip stream"),
                "{error:#}"
            );
        }

        fs::write(&source, make_archive(MAX_TAR_PADDING_BYTES)).unwrap();
        let error = stage_archive(&source, root.path()).unwrap_err();
        assert!(
            error.to_string().contains("after the tar end marker"),
            "{error:#}"
        );
    }

    #[test]
    fn rollback_removes_new_files_and_restores_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let existing = root.path().join("existing");
        let created = root.path().join("created");
        let backup = root.path().join("existing.bak");
        fs::write(&existing, b"new").unwrap();
        fs::write(&backup, b"old").unwrap();
        fs::write(&created, b"created").unwrap();

        let errors = rollback_applied(&[
            AppliedRestore {
                target_path: existing.clone(),
                backup_path: Some(backup),
                original_mode: None,
            },
            AppliedRestore {
                target_path: created.clone(),
                backup_path: None,
                original_mode: None,
            },
        ]);

        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(fs::read(existing).unwrap(), b"old");
        assert!(!created.exists());
    }

    /// Devin's user config moves to `%APPDATA%\devin` only on Windows
    /// (<https://docs.devin.ai/cli/reference/configuration/global-vs-local>),
    /// so `run` sets `overrides.devin` there and nowhere else.
    #[test]
    fn devin_user_config_entries_follow_the_windows_root() {
        let home = Path::new("/home/alice");
        let cwd = Path::new("/repo");
        let appdata_devin = Path::new("/appdata/devin");
        let entry = |scope, target_relative: &str| AgentBackupEntry {
            agent: AgentKind::Devin,
            asset_kind: ai_memory_core::agent_backup::AgentAssetKind::McpConfig,
            scope,
            archive_path: "devin/asset".to_string(),
            target_relative: target_relative.to_string(),
            sanitized: false,
            sha256: None,
            mode: None,
        };
        let resolve = |scope, target_relative, devin| {
            let overrides = TargetOverrides {
                claude: None,
                codex: None,
                copilot: None,
                devin,
                gemini: None,
                grok: None,
                hermes: None,
                junie: None,
                kimi: None,
                kiro: None,
                qwen: None,
                mcode: None,
            };
            resolve_target(&entry(scope, target_relative), home, cwd, overrides).unwrap()
        };
        let global = AgentAssetScope::Global;
        let windows = Some(appdata_devin);

        let (base, target) = resolve(global, ".config/devin/mcp_config.json", windows);
        assert_eq!(base, appdata_devin);
        assert_eq!(target, appdata_devin.join("mcp_config.json"));
        let (base, target) = resolve(global, ".config/devin/skills/demo/SKILL.md", windows);
        assert_eq!(base, appdata_devin);
        assert_eq!(target, appdata_devin.join("skills/demo/SKILL.md"));

        // Controls: no Windows root, a legacy `.devin/` entry, a project entry.
        let (base, target) = resolve(global, ".config/devin/mcp_config.json", None);
        assert_eq!(base, home);
        assert_eq!(target, home.join(".config/devin/mcp_config.json"));
        let (base, target) = resolve(global, ".devin/config.json", windows);
        assert_eq!(base, home);
        assert_eq!(target, home.join(".devin/config.json"));
        let project = AgentAssetScope::Project;
        let (base, target) = resolve(project, ".devin/skills/demo/SKILL.md", windows);
        assert_eq!(base, cwd);
        assert_eq!(target, cwd.join(".devin/skills/demo/SKILL.md"));
    }
}
