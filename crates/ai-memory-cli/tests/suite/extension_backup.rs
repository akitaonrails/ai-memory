//! A regenerated agent extension keeps its displaced copy under the data dir,
//! never beside the extension. Pi and OMP discover **every** direct
//! child of an `<agent dir>/extensions` directory and load only
//! `.ts`/`.js`/`.mts`/`.mjs`, so a sibling `.bak-<ts>` becomes a "Skipped
//! extension" diagnostic on every agent start.

use std::path::Path;
use std::process::Output;

use crate::e2e_support::hermetic;

const BIN: &str = env!("CARGO_BIN_EXE_ai-memory");

/// A different `port` between runs is a real content change: that is what displaces the previous file.
fn install(root: &Path, agent: &str, extension: &Path, port: u16) -> Output {
    hermetic(BIN)
        .args(["install-hooks", "--agent", agent])
        .args(["--server-url", &format!("http://127.0.0.1:{port}")])
        .arg("--config-file")
        .arg(extension)
        .arg("--apply")
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("AI_MEMORY_HOME", root)
        .env("AI_MEMORY_DATA_DIR", root.join("data"))
        .env("PI_CODING_AGENT_DIR", root.join("pi"))
        .current_dir(root)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "install-hooks failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// No sibling file may survive: both harnesses reject anything that is not a source file.
fn assert_extension_dir_holds_only(root: &Path, extension_name: &str) {
    let dir = root.join("extensions");
    assert_eq!(names(&dir), vec![extension_name.to_string()]);
}

/// Exactly one displaced copy, byte-identical to the previous content.
fn assert_one_private_backup(root: &Path, extension_name: &str, previous: &str) {
    let stem = extension_name.trim_end_matches(".ts");
    let backups = root.join("data").join("backups").join("agent-extensions");
    let files = names(&backups);
    assert_eq!(files.len(), 1, "expected one backup, found {files:?}");
    let backup = &files[0];
    assert!(
        backup.starts_with(&format!("{stem}-")) && backup.ends_with(".ts"),
        "unexpected backup name {backup}"
    );
    let written = std::fs::read_to_string(backups.join(backup)).unwrap();
    assert_eq!(written, previous);
}

fn regenerate_twice(agent: &str, extension_name: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir(root.join("extensions")).unwrap();
    let extension = root.join("extensions").join(extension_name);

    let created = stdout(&install(root, agent, &extension, 49374));
    assert!(created.contains("new"), "{created}");
    assert_extension_dir_holds_only(root, extension_name);
    let first = std::fs::read_to_string(&extension).unwrap();

    let updated = stdout(&install(root, agent, &extension, 49375));
    assert!(updated.contains("backup written under"), "{updated}");
    assert_extension_dir_holds_only(root, extension_name);
    assert_one_private_backup(root, extension_name, &first);

    let again = stdout(&install(root, agent, &extension, 49375));
    assert!(again.contains("already up to date"), "{again}");
    assert_extension_dir_holds_only(root, extension_name);
    assert_one_private_backup(root, extension_name, &first);
}

#[test]
fn a_regenerated_pi_extension_backs_up_outside_its_directory() {
    regenerate_twice("pi", "ai-memory-pi.ts");
}

#[test]
fn a_regenerated_omp_extension_backs_up_outside_its_directory() {
    regenerate_twice("omp", "ai-memory-omp.ts");
}

/// An upgrade also moves the `.bak-<ts>` siblings an older release left, but
/// only this agent's generated copies: another agent's backup and a file the
/// operator wrote stay where they are.
fn relocates_old_sibling_backups(agent: &str, other: &str, extension_name: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir(root.join("extensions")).unwrap();
    let extension = root.join("extensions").join(extension_name);
    stdout(&install(root, agent, &extension, 49374));
    let ours = std::fs::read_to_string(&extension).unwrap();

    let other_tmp = tempfile::tempdir().unwrap();
    let other_extension = other_tmp.path().join("other.ts");
    stdout(&install(other_tmp.path(), other, &other_extension, 49374));
    let theirs = std::fs::read_to_string(&other_extension).unwrap();

    let dir = root.join("extensions");
    std::fs::write(dir.join(format!("{extension_name}.bak-1700000000")), &ours).unwrap();
    std::fs::write(dir.join("ai-memory.ts.bak-1700000001-1"), &ours).unwrap();
    std::fs::write(dir.join("ai-memory.ts.bak-1700000002"), &theirs).unwrap();
    std::fs::write(
        dir.join(format!("{extension_name}.bak-1700000003")),
        "mine\n",
    )
    .unwrap();

    let again = stdout(&install(root, agent, &extension, 49374));
    assert!(again.contains("already up to date"), "{again}");
    assert!(again.contains("Moved 2 older extension backup"), "{again}");
    assert_eq!(
        names(&dir),
        vec![
            extension_name.to_string(),
            format!("{extension_name}.bak-1700000003"),
            "ai-memory.ts.bak-1700000002".to_string(),
        ]
    );
    let stem = extension_name.trim_end_matches(".ts");
    let backups = root.join("data").join("backups").join("agent-extensions");
    assert_eq!(
        names(&backups),
        vec![
            format!("{stem}-1700000000.ts"),
            format!("{stem}-1700000001-1.ts"),
        ]
    );
    for name in names(&backups) {
        assert_eq!(std::fs::read_to_string(backups.join(name)).unwrap(), ours);
    }
}

#[test]
fn a_pi_upgrade_moves_its_old_sibling_backups() {
    relocates_old_sibling_backups("pi", "omp", "ai-memory-pi.ts");
}

#[test]
fn an_omp_upgrade_moves_its_old_sibling_backups() {
    relocates_old_sibling_backups("omp", "pi", "ai-memory-omp.ts");
}
