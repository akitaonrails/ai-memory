//! Offline removal from one explicitly selected, relocated profile.
//! No global discovery, service control, credential cleanup, or process launch.

use crate::cli::DisconnectProfileArgs;
use serde::Serialize;

#[derive(Debug, Serialize)]
struct Operation {
    path: String,
    kind: &'static str,
}

#[derive(Debug, Serialize)]
struct Scope {
    config_dir: String,
}

#[derive(Debug, Serialize)]
struct Report {
    schema_version: u32,
    action: &'static str,
    agent: &'static str,
    scope: Scope,
    status: &'static str,
    plan_digest: Option<String>,
    operations: Vec<Operation>,
    completed: Vec<String>,
    reason: Option<String>,
    recovery_dir: Option<String>,
}

impl Report {
    fn new(args: &DisconnectProfileArgs) -> Self {
        Self {
            schema_version: 1,
            action: "disconnect-profile",
            agent: "claude-code",
            scope: Scope {
                config_dir: args.config_dir.to_string_lossy().into_owned(),
            },
            status: "rejected",
            plan_digest: None,
            operations: Vec::new(),
            completed: Vec::new(),
            reason: None,
            recovery_dir: None,
        }
    }
}

/// Inspect or apply an explicitly confirmed profile plan.
pub fn run(args: DisconnectProfileArgs) -> anyhow::Result<()> {
    let report = execute(&args);
    // JSON is also the default presentation: stable protocol values are not
    // localized, and config content never enters the report.
    println!("{}", serde_json::to_string_pretty(&report)?);
    if matches!(report.status, "rejected" | "partial") {
        anyhow::bail!("profile disconnect did not complete");
    }
    Ok(())
}

fn execute(args: &DisconnectProfileArgs) -> Report {
    let mut report = Report::new(args);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Err(reason) = disk::execute(args, &mut report) {
        report.status = if report.recovery_dir.is_some() {
            "partial"
        } else {
            "rejected"
        };
        report.reason = Some(reason.to_string());
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        report.reason = Some("unsupported-platform".into());
    }
    report
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod disk {
    use super::*;
    use ai_memory_core::routing_skills::{MANAGED_MARKER, MANAGED_SKILLS};
    use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
    use sha2::{Digest, Sha256};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path};

    type Result<T> = std::result::Result<T, &'static str>;
    const MAX_FILE: u64 = 4 * 1024 * 1024;

    struct Snapshot {
        parent: File,
        name: String,
        path: String,
        original: Vec<u8>,
        replacement: Option<Vec<u8>>,
        identity: String,
    }

    fn identity(file: &File) -> Result<String> {
        let m = file.metadata().map_err(|_| "metadata-unavailable")?;
        Ok(format!(
            "{}:{}:{}:{}:{}:{}:{}",
            m.dev(),
            m.ino(),
            m.mode(),
            m.nlink(),
            m.len(),
            m.mtime(),
            m.mtime_nsec()
        ))
    }

    fn directory(parent: &File, name: &std::ffi::OsStr) -> Result<File> {
        fs::openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|_| "unsafe-directory")
    }

    fn root(path: &Path) -> Result<File> {
        if !path.is_absolute() || path.parent().is_none() {
            return Err("absolute-profile-required");
        }
        let normalized: std::path::PathBuf = path.components().collect();
        if normalized.as_os_str() != path.as_os_str() {
            return Err("non-normal-profile-path");
        }
        let mut current = File::open("/").map_err(|_| "root-unavailable")?;
        for part in path.components() {
            match part {
                Component::RootDir => {}
                Component::Normal(name) => current = directory(&current, name)?,
                _ => return Err("non-normal-profile-path"),
            }
        }
        Ok(current)
    }

    fn read(parent: &File, name: &str) -> Result<Option<(File, Vec<u8>)>> {
        let fd = match fs::openat(
            parent,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(_) => return Err("unsafe-file"),
        };
        let mut file = File::from(fd);
        let m = file.metadata().map_err(|_| "metadata-unavailable")?;
        if !m.is_file() || m.nlink() != 1 || m.len() > MAX_FILE {
            return Err("unsafe-file");
        }
        let before = identity(&file)?;
        let mut bytes = Vec::new();
        (&mut file)
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "read-failed")?;
        if bytes.len() as u64 > MAX_FILE || before != identity(&file)? {
            return Err("profile-drift");
        }
        Ok(Some((file, bytes)))
    }

    fn parent_for(root: &File, path: &str) -> Result<Option<(File, String)>> {
        let mut dir = root.try_clone().map_err(|_| "root-unavailable")?;
        let parts: Vec<_> = path.split('/').collect();
        for name in &parts[..parts.len() - 1] {
            match fs::statat(&dir, *name, AtFlags::SYMLINK_NOFOLLOW) {
                Err(rustix::io::Errno::NOENT) => return Ok(None),
                Err(_) => return Err("unsafe-directory"),
                Ok(_) => dir = directory(&dir, std::ffi::OsStr::new(name))?,
            }
        }
        Ok(Some((dir, parts[parts.len() - 1].to_string())))
    }

    fn snapshot(
        root: &File,
        path: &str,
        mcp_url: &str,
        hash: &mut Sha256,
    ) -> Result<Option<Snapshot>> {
        hash.update(path.as_bytes());
        let Some((parent, name)) = parent_for(root, path)? else {
            hash.update(b"absent-parent");
            return Ok(None);
        };
        let Some((file, original)) = read(&parent, &name)? else {
            hash.update(b"absent-file");
            return Ok(None);
        };
        let id = identity(&file)?;
        hash.update(id.as_bytes());
        hash.update(&original);
        let content = std::str::from_utf8(&original).map_err(|_| "unsupported-encoding")?;
        if path == "settings.json" {
            let settings: serde_json::Value =
                serde_json::from_str(content).map_err(|_| "invalid-wiring")?;
            if settings
                .get("enabledPlugins")
                .and_then(|v| v.as_object())
                .is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|(key, value)| key.contains("ai-memory") && value != false)
                })
            {
                return Err("plugin-layout-unsupported");
            }
        }
        let replacement = if path.starts_with("skills/") {
            if !content.contains(MANAGED_MARKER) {
                return Err("unmanaged-skill");
            }
            None
        } else {
            let next = super::super::uninstall::disconnect_profile_content(path, content, mcp_url)
                .map_err(|_| "invalid-wiring")?
                .ok_or("unsupported-wiring")?;
            if next.as_bytes() == original {
                return Ok(None);
            }
            Some(next.into_bytes())
        };
        Ok(Some(Snapshot {
            parent,
            name,
            path: path.into(),
            original,
            replacement,
            identity: id,
        }))
    }

    fn plan(root: &File, path: &Path, mcp_url: &str) -> Result<(String, Vec<Snapshot>)> {
        match fs::statat(root, "plugins", AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => {}
            _ => return Err("plugin-layout-unsupported"),
        }
        // A relocated profile keeps MCP inside its root. The default Claude
        // home instead reads a sibling ~/.claude.json and is not this scope.
        if path.file_name().is_some_and(|name| name == ".claude") {
            return Err("default-profile-unsupported");
        }
        let mut hash = Sha256::new();
        hash.update(b"disconnect-profile-v1\0claude-code\0");
        hash.update(path.as_os_str().as_encoded_bytes());
        hash.update(mcp_url.as_bytes());
        // Directory timestamps change when the lock/recovery area is created;
        // only its stable identity binds the preview to the selected root.
        let m = root.metadata().map_err(|_| "metadata-unavailable")?;
        hash.update(format!("{}:{}", m.dev(), m.ino()).as_bytes());
        let mut files = Vec::new();
        for path in ["settings.json", ".claude.json", "CLAUDE.md"]
            .into_iter()
            .map(String::from)
            .chain(
                MANAGED_SKILLS
                    .iter()
                    .map(|skill| format!("skills/{}", skill.relative_path)),
            )
        {
            if let Some(file) = snapshot(root, &path, mcp_url, &mut hash)? {
                files.push(file);
            }
        }
        Ok((format!("{:x}", hash.finalize()), files))
    }

    fn private_file(dir: &File, name: &str) -> Result<File> {
        fs::openat(
            dir,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map(File::from)
        .map_err(|_| "recovery-create-failed")
    }

    fn same_root(path: &Path, anchored: &File) -> Result<()> {
        let current = root(path)?;
        let a = current.metadata().map_err(|_| "metadata-unavailable")?;
        let b = anchored.metadata().map_err(|_| "metadata-unavailable")?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err("profile-drift");
        }
        Ok(())
    }

    pub(super) fn execute(args: &DisconnectProfileArgs, report: &mut Report) -> Result<()> {
        let root = root(&args.config_dir)?;
        let (digest, files) = plan(&root, &args.config_dir, &args.mcp_url)?;
        report.plan_digest = Some(digest.clone());
        report.operations = files
            .iter()
            .map(|file| Operation {
                path: file.path.clone(),
                kind: if file.replacement.is_some() {
                    "rewrite"
                } else {
                    "remove"
                },
            })
            .collect();
        if !args.apply {
            report.status = if files.is_empty() { "noop" } else { "planned" };
            return Ok(());
        }
        if !args.yes || args.expected_plan_digest.as_deref() != Some(&digest) {
            return Err("plan-digest-mismatch");
        }
        if files.is_empty() {
            report.status = "noop";
            return Ok(());
        }
        let lock = fs::openat(
            &root,
            ".ai-memory-disconnect.lock",
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map(File::from)
        .map_err(|_| "unsafe-lock")?;
        let metadata = lock.metadata().map_err(|_| "unsafe-lock")?;
        if !metadata.is_file() || metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
            return Err("unsafe-lock");
        }
        fs2::FileExt::try_lock_exclusive(&lock).map_err(|_| "profile-busy")?;
        same_root(&args.config_dir, &root)?;
        let (locked_digest, files) = plan(&root, &args.config_dir, &args.mcp_url)?;
        if locked_digest != digest {
            return Err("profile-drift");
        }
        apply(&root, &args.config_dir, files, report, &mut |_, _| Ok(()))?;
        same_root(&args.config_dir, &root)?;
        let (_, remaining) = plan(&root, &args.config_dir, &args.mcp_url)?;
        if !remaining.is_empty() {
            return Err("concurrent-wiring");
        }
        report.status = "applied";
        Ok(())
    }

    fn apply(
        root: &File,
        root_path: &Path,
        files: Vec<Snapshot>,
        report: &mut Report,
        before: &mut impl FnMut(usize, &str) -> Result<()>,
    ) -> Result<()> {
        let recovery_name = format!(".ai-memory-disconnect-{}", uuid::Uuid::new_v4());
        fs::mkdirat(
            root,
            recovery_name.as_str(),
            Mode::RUSR | Mode::WUSR | Mode::XUSR,
        )
        .map_err(|_| "recovery-create-failed")?;
        let recovery = directory(root, std::ffi::OsStr::new(&recovery_name))?;
        report.recovery_dir = Some(recovery_name);
        let mut manifest = private_file(&recovery, "manifest.json")?;
        let entries: Vec<_> = files.iter().enumerate().map(|(index, file)| serde_json::json!({
            "path": file.path,
            "recovery_file": format!("{index}.original"),
            "original_sha256": format!("{:x}", Sha256::digest(&file.original)),
            "replacement_sha256": file.replacement.as_ref().map(|bytes| format!("{:x}", Sha256::digest(bytes))),
        })).collect();
        let journal = serde_json::json!({ "schema_version": 1, "plan_digest": report.plan_digest, "operations": entries });
        serde_json::to_writer(&mut manifest, &journal).map_err(|_| "recovery-write-failed")?;
        manifest.sync_all().map_err(|_| "recovery-sync-failed")?;
        recovery.sync_all().map_err(|_| "recovery-sync-failed")?;
        root.sync_all().map_err(|_| "recovery-sync-failed")?;
        for (index, file) in files.into_iter().enumerate() {
            before(index, "before")?;
            same_root(root_path, root)?;
            // Reopen every parent through the anchored root to detect a moved
            // skill directory. All later IO uses these pinned descriptors.
            let Some((parent, _)) = parent_for(root, &file.path)? else {
                return Err("profile-drift");
            };
            let a = parent.metadata().map_err(|_| "metadata-unavailable")?;
            let b = file.parent.metadata().map_err(|_| "metadata-unavailable")?;
            if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
                return Err("profile-drift");
            }
            let Some((current, bytes)) = read(&file.parent, &file.name)? else {
                return Err("profile-drift");
            };
            if identity(&current)? != file.identity || bytes != file.original {
                return Err("profile-drift");
            }
            before(index, "verified")?;
            let backup = format!("{index}.original");
            if let Some(replacement) = &file.replacement {
                let mut stage = private_file(&recovery, &backup)?;
                stage
                    .write_all(replacement)
                    .map_err(|_| "recovery-write-failed")?;
                stage.sync_all().map_err(|_| "recovery-sync-failed")?;
                recovery.sync_all().map_err(|_| "recovery-sync-failed")?;
                before(index, "staged")?;
                // EXCHANGE retains even a version replaced after the check.
                // Never exchange back: a second external writer could already
                // have replaced the published file. Recovery is explicit.
                fs::renameat_with(
                    &recovery,
                    backup.as_str(),
                    &file.parent,
                    file.name.as_str(),
                    RenameFlags::EXCHANGE,
                )
                .map_err(|_| "exchange-failed")?;
            } else {
                fs::renameat_with(
                    &file.parent,
                    file.name.as_str(),
                    &recovery,
                    backup.as_str(),
                    RenameFlags::NOREPLACE,
                )
                .map_err(|_| "remove-failed")?;
            }
            before(index, "committed")?;
            recovery.sync_all().map_err(|_| "recovery-sync-failed")?;
            file.parent.sync_all().map_err(|_| "profile-sync-failed")?;
            let Some((saved, saved_bytes)) = read(&recovery, &backup)? else {
                return Err("recovery-missing");
            };
            // Rename can change ctime, not the identity fields used here.
            if identity(&saved)? != file.identity || saved_bytes != file.original {
                return Err("concurrent-edit-preserved");
            }
            report.completed.push(file.path);
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests;
}
