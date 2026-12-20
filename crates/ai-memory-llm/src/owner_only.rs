//! Owner-only access for credential files and private directories on
//! Windows, the counterpart of a Unix `0600`/`0700` mode.
//!
//! Windows has no mode bits, so a new file or directory inherits its
//! parent's access list: a read grant anywhere above the data dir (a sandbox
//! group on `%LOCALAPPDATA%`, say) would otherwise reach a token written
//! there. [`restrict_to_owner`] replaces that inherited list with one entry
//! for the account this process runs as.
//!
//! This is the one implementation: `ai-memory-llm`'s `auth.json` writer and
//! `ai-memory-cli`'s private dirs, hook credentials and recovery files all
//! call it. It lives here because the CLI depends on this crate, not the
//! other way round, and `ai-memory-core` does no IO.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// Strip only the Windows verbatim prefixes that are safe to render as plain
/// paths: the drive form (`\\?\C:\...`) and the UNC form (`\\?\UNC\...`,
/// any case). Unknown verbatim forms (`\\?\Volume{...}`, `\\?\GLOBALROOT`)
/// and every other path come back unchanged.
///
/// `std::fs::canonicalize` puts the prefix on the data dir. `icacls` reads
/// `?` as a wildcard and rejects it, and `cmd` and most scripts cannot use a
/// path copied out of a message with it.
pub fn strip_windows_verbatim_prefix(path: &str) -> Cow<'_, str> {
    let Some(rest) = path.strip_prefix(r"\\?\") else {
        return Cow::Borrowed(path);
    };

    if rest.len() >= 3
        && rest.as_bytes()[0].is_ascii_alphabetic()
        && rest.as_bytes()[1] == b':'
        && rest.as_bytes()[2] == b'\\'
    {
        return Cow::Borrowed(rest);
    }

    let bytes = rest.as_bytes();
    if bytes.len() >= 4
        && bytes[0].eq_ignore_ascii_case(&b'U')
        && bytes[1].eq_ignore_ascii_case(&b'N')
        && bytes[2].eq_ignore_ascii_case(&b'C')
        && bytes[3] == b'\\'
    {
        return Cow::Owned(format!(r"\\{}", &rest[4..]));
    }

    Cow::Borrowed(path)
}

/// `path` in the form to pass to `icacls.exe`: without a safe `\\?\`
/// verbatim prefix ([`strip_windows_verbatim_prefix`]). Non-UTF-8 paths and
/// unknown verbatim forms pass through unchanged.
pub fn icacls_target_path(path: &Path) -> Cow<'_, Path> {
    let Some(text) = path.to_str() else {
        return Cow::Borrowed(path);
    };
    match strip_windows_verbatim_prefix(text) {
        Cow::Borrowed(stripped) if stripped.len() == text.len() => Cow::Borrowed(path),
        Cow::Borrowed(stripped) => Cow::Borrowed(Path::new(stripped)),
        Cow::Owned(stripped) => Cow::Owned(PathBuf::from(stripped)),
    }
}

/// Resolve a Windows built-in tool (`icacls.exe`, `whoami.exe`) under
/// `system_root`'s `System32`, so a Git for Windows / MSYS2 tool earlier on
/// `PATH` (notably `whoami.exe`) cannot shadow or hijack it. Falls back to
/// the bare command name only when `SystemRoot` is unset, empty or blank.
#[cfg(any(windows, test))]
fn windows_system32_tool_in(system_root: Option<std::ffi::OsString>, exe_name: &str) -> PathBuf {
    if let Some(root) =
        system_root.filter(|v| !v.is_empty() && v.to_str().is_none_or(|t| !t.trim().is_empty()))
    {
        PathBuf::from(root).join("System32").join(exe_name)
    } else {
        PathBuf::from(exe_name.strip_suffix(".exe").unwrap_or(exe_name))
    }
}

/// The path of the Windows built-in tool `exe_name` (for example
/// `icacls.exe`) under `%SystemRoot%\System32`, so a tool earlier on `PATH`
/// cannot shadow it. The bare command name only when `SystemRoot` is unset.
#[cfg(windows)]
pub fn windows_system32_tool(exe_name: &str) -> PathBuf {
    windows_system32_tool_in(std::env::var_os("SystemRoot"), exe_name)
}

/// Replace `path`'s inherited access list with one entry: full control for
/// the account this process runs as. A directory passes that entry on to
/// everything created inside it (`(OI)(CI)`).
///
/// Explicit entries an operator added to `path` itself are kept. The account
/// is named by SID, so the grant does not depend on the display language or
/// on how the account name resolves.
///
/// # Errors
/// The current account's SID cannot be read, or `icacls` fails; callers
/// treat that as a failed write rather than leave the secret readable.
#[cfg(windows)]
pub fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
    let sid = current_account_sid()?;
    let grant = if path.is_dir() {
        format!("*{sid}:(OI)(CI)F")
    } else {
        format!("*{sid}:F")
    };
    let target = icacls_target_path(path);
    let output = std::process::Command::new(windows_system32_tool("icacls.exe"))
        .arg(target.as_ref())
        .args(["/inheritance:r", "/grant:r"])
        .arg(grant)
        .arg("/q")
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "icacls could not restrict {} to the current account",
            path.display()
        )))
    }
}

/// The SID of the account this process runs as, from `whoami /user`.
///
/// # Errors
/// `whoami` cannot run, fails, or reports no well-formed SID.
#[cfg(windows)]
pub fn current_account_sid() -> std::io::Result<String> {
    let output = std::process::Command::new(windows_system32_tool("whoami.exe"))
        .args(["/user", "/fo", "csv", "/nh"])
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(
            "whoami could not report the current account",
        ));
    }
    parse_whoami_sid(&String::from_utf8_lossy(&output.stdout))
        .ok_or_else(|| std::io::Error::other("whoami reported no SID for the current account"))
}

/// The SID column of `whoami /user /fo csv /nh` (`"domain\user","S-1-5-..."`).
/// Only a well-formed SID comes back, so nothing else reaches `icacls`.
#[cfg(any(windows, test))]
fn parse_whoami_sid(csv: &str) -> Option<String> {
    let sid = csv
        .lines()
        .next()?
        .rsplit(',')
        .next()?
        .trim()
        .trim_matches('"');
    let valid = sid.starts_with("S-1-")
        && sid.len() > 4
        && sid[4..]
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    valid.then(|| sid.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    /// Only a well-formed SID reaches `icacls`; anything else from `whoami`
    /// is refused rather than passed on as an account to grant.
    #[test]
    fn parse_whoami_sid_takes_only_a_well_formed_sid() {
        assert_eq!(
            parse_whoami_sid("\"host\\user\",\"S-1-5-21-1-2-3-1001\"\r\n").as_deref(),
            Some("S-1-5-21-1-2-3-1001")
        );
        for bad in [
            "",
            "\"host\\user\"",
            "\"host\\user\",\"S-1-\"",
            "\"host\\user\",\"S-1-5-x\"",
            "\"host\\user\",\"Everyone:F\"",
            "\"host\\user\",\"S-1-5--1\"",
            "\"u\",\"*S-1-5-32-545:F\"",
        ] {
            assert_eq!(parse_whoami_sid(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn windows_system32_tool_in_resolves_under_system_root_and_falls_back_when_unset() {
        assert_eq!(
            windows_system32_tool_in(Some(OsString::from(r"C:\Windows")), "icacls.exe"),
            PathBuf::from(r"C:\Windows")
                .join("System32")
                .join("icacls.exe")
        );
        assert_eq!(
            windows_system32_tool_in(Some(OsString::from(r"C:\Windows")), "whoami.exe"),
            PathBuf::from(r"C:\Windows")
                .join("System32")
                .join("whoami.exe")
        );
        for unset in [None, Some(OsString::new()), Some(OsString::from("   "))] {
            assert_eq!(
                windows_system32_tool_in(unset.clone(), "icacls.exe"),
                PathBuf::from("icacls"),
                "{unset:?}"
            );
            assert_eq!(
                windows_system32_tool_in(unset.clone(), "whoami.exe"),
                PathBuf::from("whoami"),
                "{unset:?}"
            );
        }
    }

    /// The data dir is canonicalized, which on Windows yields a `\\?\` path
    /// that `icacls` rejects; the drive and UNC forms reach it plain.
    #[test]
    fn icacls_target_path_strips_safe_verbatim_prefixes() {
        for (input, expected) in [
            (
                r"\\?\C:\Users\me\data\auth-token",
                r"C:\Users\me\data\auth-token",
            ),
            (r"\\?\UNC\server\share\data", r"\\server\share\data"),
            (
                r"\\?\unc\server\share\auth.json",
                r"\\server\share\auth.json",
            ),
            (r"C:\Users\me\data", r"C:\Users\me\data"),
            (
                r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\m",
                r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\m",
            ),
        ] {
            assert_eq!(
                icacls_target_path(Path::new(input)).as_ref(),
                Path::new(expected),
                "{input}"
            );
        }
    }

    #[test]
    fn strip_windows_verbatim_prefix_handles_drive_paths() {
        assert_eq!(
            &*strip_windows_verbatim_prefix(r"\\?\C:\Users\me\AppData\Local\ai-memory"),
            r"C:\Users\me\AppData\Local\ai-memory"
        );
        assert_eq!(
            &*strip_windows_verbatim_prefix(r"\\?\c:\Users\me\AppData\Local\ai-memory"),
            r"c:\Users\me\AppData\Local\ai-memory"
        );
    }

    #[test]
    fn strip_windows_verbatim_prefix_handles_unc_case_insensitively() {
        assert_eq!(
            &*strip_windows_verbatim_prefix(r"\\?\UNC\server\share\m"),
            r"\\server\share\m"
        );
        assert_eq!(
            &*strip_windows_verbatim_prefix(r"\\?\unc\Server\Share\m"),
            r"\\Server\Share\m"
        );
    }

    #[test]
    fn strip_windows_verbatim_prefix_leaves_non_verbatim_paths_untouched() {
        assert_eq!(
            &*strip_windows_verbatim_prefix(r"C:\Users\me\ai-memory"),
            r"C:\Users\me\ai-memory"
        );
        assert_eq!(
            &*strip_windows_verbatim_prefix("/home/alice/.local/share/ai-memory"),
            "/home/alice/.local/share/ai-memory"
        );
    }

    #[test]
    fn strip_windows_verbatim_prefix_leaves_unknown_forms_untouched() {
        assert_eq!(
            &*strip_windows_verbatim_prefix(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\m"),
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\m"
        );
        assert_eq!(
            &*strip_windows_verbatim_prefix(r"\\?\GLOBALROOT\Device\HarddiskVolume1\m"),
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\m"
        );
        assert_eq!(
            &*strip_windows_verbatim_prefix(r"\\.\PhysicalDrive0"),
            r"\\.\PhysicalDrive0"
        );
        assert_eq!(
            &*strip_windows_verbatim_prefix(r"\\?\C:relative\m"),
            r"\\?\C:relative\m"
        );
    }
}
