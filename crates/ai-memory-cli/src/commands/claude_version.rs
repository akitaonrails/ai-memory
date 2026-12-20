//! Which Claude Code hook events the installed `claude` understands.
//!
//! Claude Code added the `Interrupt` hook event in v2.1.335
//! (<https://code.claude.com/docs/en/changelog>, 2.1.335: "Added an
//! `Interrupt` hook event that fires when a turn is interrupted"). An older
//! release does not fire it, and it warns about the unknown event in a
//! dialog at every launch until the user dismisses it (#3062). So
//! `install-hooks` asks `claude --version` once and leaves `Interrupt` out
//! for a release that predates it.
//!
//! A version it cannot learn (no `claude` on `PATH`, as in the Docker
//! wrapper's container; a probe that fails, hangs or prints something else)
//! keeps the event: Claude Code updates itself, a missing `Interrupt` loses
//! every interrupted turn's end without a trace, and an extra one costs a
//! dismissible warning.

use std::ffi::OsStr;
use std::time::Duration;

use crate::commands::run::EffectiveChildEnv;

/// The first Claude Code release that fires `Interrupt`.
pub(crate) const INTERRUPT_MIN_VERSION: (u64, u64, u64) = (2, 1, 335);

/// The Claude Code event this module gates.
pub(crate) const INTERRUPT_EVENT: &str = "Interrupt";

/// Budget for `claude --version`. Shorter than OpenCode's: the answer only
/// trims one event, and `ai-memory run` and `upgrade` reinstall hooks too.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether to wire Claude Code's `Interrupt` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InterruptHook {
    /// The installed Claude Code fires it, or its version is unknown.
    Install,
    /// The installed Claude Code predates it; `version` is what it reported.
    Skip {
        /// The version `claude --version` printed, e.g. `2.1.332`.
        version: String,
    },
}

/// Decide from the `claude` the child environment's `PATH` resolves.
pub(crate) fn interrupt_hook(env: &EffectiveChildEnv) -> InterruptHook {
    interrupt_hook_with_timeout(env, PROBE_TIMEOUT)
}

fn interrupt_hook_with_timeout(env: &EffectiveChildEnv, timeout: Duration) -> InterruptHook {
    let Some(resolved) = super::run::resolve_program(OsStr::new("claude"), env.executable_search())
    else {
        return InterruptHook::Install;
    };
    match super::opencode_dialect::probe_version_output("Claude Code", &resolved, env, timeout) {
        Ok(output) => interrupt_hook_for_output(&output),
        Err(error) => {
            tracing::debug!(%error, "Claude Code version unknown; wiring Interrupt");
            InterruptHook::Install
        }
    }
}

/// Decide from `claude --version` output (`2.1.352 (Claude Code)`).
fn interrupt_hook_for_output(output: &str) -> InterruptHook {
    match parse_version(output) {
        Some((version, parsed)) if parsed < INTERRUPT_MIN_VERSION => InterruptHook::Skip {
            version: version.to_string(),
        },
        _ => InterruptHook::Install,
    }
}

/// The leading `major.minor.patch` of the first line, with an optional `v`;
/// a pre-release or build suffix on the patch is ignored.
fn parse_version(output: &str) -> Option<(&str, (u64, u64, u64))> {
    let token = output.split_whitespace().next()?;
    let token = token.strip_prefix('v').unwrap_or(token);
    let mut parts = token.splitn(3, '.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch_text = parts.next()?;
    let digits = patch_text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(patch_text.len());
    let patch = patch_text[..digits].parse().ok()?;
    Some((token, (major, minor, patch)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_before_2_1_335_skip_interrupt() {
        for (output, expected) in [
            (
                "2.1.332 (Claude Code)",
                InterruptHook::Skip {
                    version: "2.1.332".into(),
                },
            ),
            (
                "2.1.334",
                InterruptHook::Skip {
                    version: "2.1.334".into(),
                },
            ),
            (
                "1.9.999 (Claude Code)",
                InterruptHook::Skip {
                    version: "1.9.999".into(),
                },
            ),
            ("2.1.335 (Claude Code)", InterruptHook::Install),
            ("2.1.352 (Claude Code)", InterruptHook::Install),
            ("v2.2.0", InterruptHook::Install),
            ("3.0.0-beta.1 (Claude Code)", InterruptHook::Install),
        ] {
            assert_eq!(interrupt_hook_for_output(output), expected, "{output}");
        }
    }

    #[test]
    fn an_unreadable_version_keeps_interrupt() {
        for output in ["", "Claude Code", "2.1", "two.one.three", "2.1.x"] {
            assert_eq!(
                interrupt_hook_for_output(output),
                InterruptHook::Install,
                "{output:?}"
            );
        }
    }

    #[test]
    fn no_claude_on_path_keeps_interrupt() {
        let empty = tempfile::tempdir().unwrap();
        let env = EffectiveChildEnv::for_tests([("PATH", empty.path().as_os_str())]);
        assert_eq!(interrupt_hook(&env), InterruptHook::Install);
        let unset = EffectiveChildEnv::for_tests(std::iter::empty::<(&str, &str)>());
        assert_eq!(interrupt_hook(&unset), InterruptHook::Install);
    }

    #[cfg(unix)]
    fn fake_claude(script: &str) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("claude");
        std::fs::write(&executable, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        temp
    }

    #[cfg(unix)]
    #[test]
    fn the_probe_reads_the_claude_on_the_child_path() {
        for (printed, expected) in [
            (
                "2.1.332 (Claude Code)",
                InterruptHook::Skip {
                    version: "2.1.332".into(),
                },
            ),
            ("2.1.335 (Claude Code)", InterruptHook::Install),
        ] {
            let temp = fake_claude(&format!("printf '%s\\n' '{printed}'"));
            let env = EffectiveChildEnv::for_tests([("PATH", temp.path().as_os_str())]);
            assert_eq!(interrupt_hook(&env), expected, "{printed}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_or_hung_probe_keeps_interrupt() {
        let failing = fake_claude("echo boom >&2; exit 3");
        let env = EffectiveChildEnv::for_tests([("PATH", failing.path().as_os_str())]);
        assert_eq!(interrupt_hook(&env), InterruptHook::Install);

        let hung = fake_claude("exec /bin/sleep 5");
        let env = EffectiveChildEnv::for_tests([("PATH", hung.path().as_os_str())]);
        assert_eq!(
            interrupt_hook_with_timeout(&env, Duration::from_millis(200)),
            InterruptHook::Install
        );
    }
}
