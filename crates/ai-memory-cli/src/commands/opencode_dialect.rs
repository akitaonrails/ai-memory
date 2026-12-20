//! OpenCode major-version resolution shared by launch and installers.

use std::ffi::OsStr;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ai_memory_workstream::OpenCodeDialect;
use anyhow::{Context as _, Result, anyhow, bail};

use crate::cli::{AgentChoice, McpClient};
use crate::commands::run::EffectiveChildEnv;

/// Budget for `opencode --version`. A cold first run of an executable can take
/// seconds (macOS scans a fresh binary, and a busy machine slows every exec), so
/// a tight limit turns a slow start into a hard failure. Every caller is a
/// one-shot command, so only a hung `opencode` pays the full wait.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_VERSION_OUTPUT: u64 = 64 * 1024;

#[derive(Debug)]
pub(crate) struct ResolvedOpenCode {
    pub(crate) dialect: OpenCodeDialect,
    pub(crate) executable: std::path::PathBuf,
}

pub(crate) fn resolve_agent(agent: AgentChoice, env: &EffectiveChildEnv) -> Result<AgentChoice> {
    if agent != AgentChoice::OpenCode {
        return Ok(agent);
    }
    match resolve_generic(None, env)?.dialect {
        OpenCodeDialect::V1 => Ok(AgentChoice::OpenCode),
        OpenCodeDialect::V2 => Ok(AgentChoice::OpenCode2),
    }
}

pub(crate) fn resolve_client(client: McpClient, env: &EffectiveChildEnv) -> Result<McpClient> {
    if client != McpClient::OpenCode {
        return Ok(client);
    }
    match resolve_generic(None, env)?.dialect {
        OpenCodeDialect::V1 => Ok(McpClient::OpenCode),
        OpenCodeDialect::V2 => Ok(McpClient::OpenCode2),
    }
}

pub(crate) fn resolve_generic(
    executable: Option<&OsStr>,
    env: &EffectiveChildEnv,
) -> Result<ResolvedOpenCode> {
    resolve_generic_with_timeout(executable, env, PROBE_TIMEOUT)
}

fn resolve_generic_with_timeout(
    executable: Option<&OsStr>,
    env: &EffectiveChildEnv,
    timeout: Duration,
) -> Result<ResolvedOpenCode> {
    let program = executable.unwrap_or_else(|| OsStr::new("opencode"));
    let resolved = super::run::resolve_program(program, env.executable_search()).ok_or_else(|| {
        anyhow!(
            "OpenCode executable `{}` was not found; install it or select an explicit opencode2 compatibility alias",
            program.to_string_lossy()
        )
    })?;
    let output = probe_version_output("OpenCode", &resolved, env, timeout)?;
    let dialect = OpenCodeDialect::parse_version_output(&output).with_context(|| {
        format!(
            "could not determine the OpenCode major from `{}` --version output {:?}; expected a semantic version with major 1 or 2",
            resolved.display(),
            output.trim()
        )
    })?;
    Ok(ResolvedOpenCode {
        dialect,
        executable: resolved,
    })
}

/// Run `<resolved> --version` in the effective child environment and return
/// its trimmed output (stdout, stderr, or both), bounded in time and size.
/// `label` names the harness in errors.
pub(crate) fn probe_version_output(
    label: &str,
    resolved: &std::path::Path,
    env: &EffectiveChildEnv,
    timeout: Duration,
) -> Result<String> {
    let mut command = Command::new(resolved);
    env.apply_to_std(&mut command);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_retrying_busy(&mut command)
        .with_context(|| format!("probing {label} executable {}", resolved.display()))?;
    let stdout = read_bounded(child.stdout.take());
    let stderr = read_bounded(child.stderr.take());
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("waiting for {label} version probe {}", resolved.display()))?
        {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(timeout_error(label, resolved, timeout));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let remaining = timeout.saturating_sub(started.elapsed());
    let stdout = stdout
        .recv_timeout(remaining)
        .map_err(|_| timeout_error(label, resolved, timeout))??;
    let remaining = timeout.saturating_sub(started.elapsed());
    let stderr = stderr
        .recv_timeout(remaining)
        .map_err(|_| timeout_error(label, resolved, timeout))??;
    if stdout.len() > MAX_VERSION_OUTPUT as usize || stderr.len() > MAX_VERSION_OUTPUT as usize {
        bail!("{label} version probe returned more than {MAX_VERSION_OUTPUT} bytes");
    }
    if !status.success() {
        bail!(
            "{label} version probe `{}` --version failed with {status}: {}",
            resolved.display(),
            String::from_utf8_lossy(&stderr).trim()
        );
    }
    let stdout = std::str::from_utf8(&stdout)
        .with_context(|| format!("{label} version output was not UTF-8"))?;
    let stderr = std::str::from_utf8(&stderr)
        .with_context(|| format!("{label} version error output was not UTF-8"))?;
    let output = match (stdout.trim(), stderr.trim()) {
        ("", "") => bail!("{label} version probe returned no output"),
        (stdout, "") => stdout.to_string(),
        ("", stderr) => stderr.to_string(),
        (stdout, stderr) => format!("{stdout}\n{stderr}"),
    };
    Ok(output)
}

/// Retry a probe while an updater or a just-finished write still owns the
/// executable. The total 80 ms retry window stays inside the probe timeout.
fn spawn_retrying_busy(command: &mut Command) -> std::io::Result<std::process::Child> {
    const ATTEMPTS: u32 = 5;
    let mut attempt = 1;
    loop {
        match command.spawn() {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < ATTEMPTS =>
            {
                attempt += 1;
                thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

fn timeout_error(label: &str, program: &std::path::Path, timeout: Duration) -> anyhow::Error {
    let mut rerun = super::render_shared::native_shell_quote(
        &super::path_util::strip_windows_verbatim_prefix(&program.to_string_lossy()),
    );
    // PowerShell reads a leading quoted word as a string expression, so a
    // quoted program only runs behind the call operator (#1462).
    if cfg!(windows) && rerun.starts_with('\'') {
        rerun.insert_str(0, "& ");
    }
    anyhow!(
        "{label} version probe timed out after {} seconds for {}; run `{} --version` and verify it exits promptly",
        timeout.as_secs_f64(),
        program.display(),
        rerun
    )
}

fn read_bounded(
    pipe: Option<impl Read + Send + 'static>,
) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let result = (|| {
            let mut bytes = Vec::new();
            if let Some(pipe) = pipe {
                pipe.take(MAX_VERSION_OUTPUT + 1).read_to_end(&mut bytes)?;
            }
            Ok(bytes)
        })();
        let _ = sender.send(result);
    });
    receiver
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use ai_memory_workstream::ManagedHarness;

    use super::*;

    /// The timeout names a command to run by hand. An npm global install on
    /// Windows lives under the user's profile, which can hold a space, so the
    /// program must be quoted, and PowerShell only runs a quoted program behind
    /// its call operator (#1462).
    #[test]
    fn the_timeout_hint_is_a_pasteable_command() {
        let program = std::path::Path::new(r"C:\Users\Ana Maria\AppData\Roaming\npm\opencode.cmd");
        let error = timeout_error("OpenCode", program, Duration::from_secs(5)).to_string();
        let call = if cfg!(windows) { "& " } else { "" };
        assert!(
            error.contains(&format!(
                r"run `{call}'C:\Users\Ana Maria\AppData\Roaming\npm\opencode.cmd' --version`"
            )),
            "{error}"
        );
    }

    #[test]
    fn explicit_v2_alias_choices_force_v2_without_probing() {
        assert_eq!(
            resolve_agent(
                AgentChoice::OpenCode2,
                &EffectiveChildEnv::from_runtime(&crate::config::RuntimeEnv::default()),
            )
            .unwrap(),
            AgentChoice::OpenCode2
        );
        assert_eq!(
            resolve_client(
                McpClient::OpenCode2,
                &EffectiveChildEnv::from_runtime(&crate::config::RuntimeEnv::default()),
            )
            .unwrap(),
            McpClient::OpenCode2
        );
    }

    #[test]
    fn version_reader_caps_captured_output() {
        let output = read_bounded(Some(std::io::Cursor::new(vec![
            b'x';
            MAX_VERSION_OUTPUT as usize
                + 128
        ])))
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .unwrap();
        assert_eq!(output.len(), MAX_VERSION_OUTPUT as usize + 1);
    }

    #[cfg(unix)]
    fn fake_version(version: &str) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("opencode");
        std::fs::write(
            &executable,
            format!("#!/bin/sh\nprintf '%s\\n' '{version}'\n"),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&executable).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(executable, permissions).unwrap();
        temp
    }

    #[cfg(unix)]
    #[test]
    fn exact_fake_executable_selects_each_dialect() {
        for (version, expected) in [
            ("1.18.34", ManagedHarness::OpenCode),
            ("opencode v2.0.23 (build abc)", ManagedHarness::OpenCode2),
        ] {
            let temp = fake_version(version);
            assert_eq!(
                resolve_generic(
                    Some(temp.path().join("opencode").as_os_str()),
                    &EffectiveChildEnv::from_runtime(&crate::config::RuntimeEnv::default()),
                )
                .unwrap()
                .dialect
                .harness(),
                expected
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn version_probe_uses_the_effective_child_environment() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("opencode");
        std::fs::write(
            &executable,
            "#!/bin/sh\n[ -z \"${HOME+x}\" ] || { printf 'ambient leak\\n'; exit 1; }\nprintf '%s.%s.0\\n' \"$OPENCODE_MAJOR\" \"$OPENCODE_MINOR\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = EffectiveChildEnv::for_tests([
            ("PATH", temp.path().as_os_str()),
            ("OPENCODE_MAJOR", OsStr::new("2")),
            ("OPENCODE_MINOR", OsStr::new("7")),
        ]);

        let resolved = resolve_generic(None, &env).unwrap();
        assert_eq!(resolved.dialect, OpenCodeDialect::V2);
        assert_eq!(resolved.executable, executable);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn version_probe_retries_a_briefly_busy_executable() {
        use std::fs::OpenOptions;

        let temp = fake_version("opencode v2.0.23");
        let executable = temp.path().join("opencode");
        let writer = OpenOptions::new().write(true).open(&executable).unwrap();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            drop(writer);
        });

        let resolved = resolve_generic_with_timeout(
            Some(executable.as_os_str()),
            &EffectiveChildEnv::from_runtime(&crate::config::RuntimeEnv::default()),
            Duration::from_secs(1),
        )
        .unwrap();
        release.join().unwrap();

        assert_eq!(resolved.dialect, OpenCodeDialect::V2);
    }

    #[cfg(unix)]
    #[test]
    fn version_probe_timeout_fails_actionably() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("opencode");
        std::fs::write(&executable, "#!/bin/sh\nexec sleep 5\n").unwrap();
        let mut permissions = std::fs::metadata(&executable).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&executable, permissions).unwrap();

        let error = resolve_generic_with_timeout(
            Some(executable.as_os_str()),
            &EffectiveChildEnv::from_runtime(&crate::config::RuntimeEnv::default()),
            Duration::from_millis(300),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("version probe timed out"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn version_probe_budget_leaves_room_for_a_slow_start() {
        use std::os::unix::fs::PermissionsExt as _;

        assert_eq!(PROBE_TIMEOUT, Duration::from_secs(10));
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("opencode");
        std::fs::write(
            &executable,
            "#!/bin/sh\nsleep 0.1\nprintf '%s\\n' '1.18.34'\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();

        let resolved = resolve_generic_with_timeout(
            Some(executable.as_os_str()),
            &EffectiveChildEnv::from_runtime(&crate::config::RuntimeEnv::default()),
            Duration::from_secs(1),
        )
        .unwrap();
        assert_eq!(resolved.dialect, OpenCodeDialect::V1);
    }

    #[cfg(windows)]
    #[test]
    fn windows_explicit_extensionless_path_resolves_the_cmd_launcher() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("opencode-custom");
        std::fs::write(
            base.with_extension("cmd"),
            "@echo off\r\necho opencode v2.0.23\r\n",
        )
        .unwrap();
        // A child started with a completely empty environment cannot run a
        // batch file on every Windows build: Windows 11 23H2's cmd.exe exits 1
        // without `SystemRoot`. A real install always carries it, so give the
        // otherwise empty test environment just that.
        let system_root = std::env::var("SystemRoot").unwrap();
        let resolved = resolve_generic(
            Some(base.as_os_str()),
            &EffectiveChildEnv::with_overrides(
                &crate::config::RuntimeEnv::default(),
                &[("SystemRoot".to_string(), system_root)],
            ),
        )
        .unwrap();
        assert_eq!(resolved.dialect, OpenCodeDialect::V2);
        // PATHEXT spells extensions in whatever case the machine defines
        // (`.CMD` on stock Windows), and Windows paths are case-insensitive.
        assert_eq!(
            resolved.executable.to_string_lossy().to_lowercase(),
            base.with_extension("cmd").to_string_lossy().to_lowercase()
        );
    }

    #[cfg(unix)]
    #[test]
    fn malformed_and_future_fake_versions_fail_actionably() {
        for version in ["OpenCode latest", "3.0.0"] {
            let temp = fake_version(version);
            let error = format!(
                "{:#}",
                resolve_generic(
                    Some(temp.path().join("opencode").as_os_str()),
                    &EffectiveChildEnv::from_runtime(&crate::config::RuntimeEnv::default()),
                )
                .unwrap_err()
            );
            assert!(
                error.contains("could not determine the OpenCode major"),
                "{error}"
            );
        }
    }
}
