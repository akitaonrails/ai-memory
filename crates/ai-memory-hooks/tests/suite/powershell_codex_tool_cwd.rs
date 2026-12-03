//! Windows PowerShell regression test for the Codex tool workdir rule.
//!
//! Codex 0.166+ reports a tool call's `workdir` as the hook input's `cwd` and
//! runs the hook in the session's directory (openai/codex #57198, #57203).
//! `Get-AiMemoryCodexToolCwd` must mirror `codex_session_cwd_for_tool` in the
//! native hook: a workdir in no repository and under no marker, existing or
//! removed, routes by the hook's own location, while a workdir inside the
//! session's checkout, another checkout or a marker directory keeps its cwd.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate should live under crates/ai-memory-hooks")
        .to_path_buf()
}

/// Each case prints `R` when the reported cwd is kept, `S` when the session's
/// directory, as `Get-Location` reports it, replaces it, `?` otherwise.
const PROGRAM: &str = r#". '__HELPER__'; $Error.Clear()
$r = $env:AI_MEMORY_TEST_ROOT
$h = Join-Path $r 'home'
$env:HOME = $h; $env:USERPROFILE = $h
$s = Join-Path $h 'codex\api'
Set-Location $s
# The session directory as PowerShell reports it: the runner's temp path can
# come back in another spelling (an 8.3 short name expanded) than the one set.
$here = (Get-Location).Path
function Case([string]$cwd) {
    $res = [string](Get-AiMemoryCodexToolCwd -Cwd $cwd)
    if ($res -eq $cwd) { 'R' } elseif ($res -eq $here) { 'S' } else { '?' }
}
$out = @(
    (Case (Join-Path $h 'codex\scratch1')),
    (Case (Join-Path $h 'codex\removed\build')),
    (Case (Join-Path $s 'crates\core')),
    (Case (Join-Path $h 'codex\web')),
    (Case (Join-Path $h 'codex\notes')),
    (Case $s),
    (Case '')
)
if ($Error.Count -ne 0) { [Console]::Error.Write(($Error | Out-String)); exit 17 }
[Console]::Out.Write(($out -join ''))
"#;

#[test]
fn codex_tool_cwd_mirrors_the_native_rule() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let home = root.join("home");
    for dir in [
        "codex/api/.git",
        "codex/api/crates/core",
        "codex/scratch1",
        "codex/web/.git",
        "codex/notes",
    ] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
    }
    std::fs::write(
        home.join("codex/notes/.ai-memory.toml"),
        b"project = \"notes\"\n",
    )
    .unwrap();

    let helper = repo_root()
        .join("hooks")
        .join("lib")
        .join("ai-memory-hook.ps1");
    let helper = helper.to_string_lossy().replace('\'', "''");
    let program = PROGRAM.replace("__HELPER__", &helper);
    let output = Command::new(ai_memory_test_support::powershell_exe())
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &program,
        ])
        .env("AI_MEMORY_TEST_ROOT", root)
        .output()
        .expect("run PowerShell Codex tool cwd rule");
    assert!(
        output.status.success(),
        "PowerShell rule failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "PowerShell rule polluted stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "SSRRRRR",
        "scratch, removed, session subdir, other checkout, marker dir, \
         session dir, empty"
    );
}
