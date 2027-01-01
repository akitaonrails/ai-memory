//! Helpers shared by this workspace's tests.
//!
//! Dev-dependency only. Nothing here ships, and nothing here may depend on
//! another workspace crate: a dev-dependency cycle makes cargo compile the
//! depended-on crate twice and the two copies' types do not unify.
//!
//! No tests of its own either (`[lib] test = false`): every test binary in the
//! workspace costs a link and, on macOS and Windows, a first-run scan, and the
//! helpers here are exercised by every test that calls them.

use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// A loopback port that refuses every connection and stays reserved for as
/// long as this value lives.
///
/// A port found by binding a listener and dropping it is free again at once,
/// so under `cargo test`, where a binary's tests run as threads in one process,
/// another test's server can take it. The "dead" endpoint then answers and
/// counts requests that were never its own (#2030). Here the socket stays
/// bound but never listens: the kernel refuses connections to it, and nothing
/// else can bind the port. Unlike [`dead_http_endpoint`], a connection to it
/// fails before it is established, which is what tests of connect-level
/// failures need.
pub struct RefusingPort {
    socket: socket2::Socket,
    addr: SocketAddr,
}

impl RefusingPort {
    /// The reserved loopback address.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Start listening on the reserved port, for a test whose server comes
    /// back at the same address. The listener is non-blocking, ready for
    /// `tokio::net::TcpListener::from_std`.
    ///
    /// # Panics
    /// Panics if the socket cannot listen.
    #[must_use]
    pub fn into_listener(self) -> TcpListener {
        self.socket
            .listen(128)
            .expect("listen on the reserved port");
        let listener: TcpListener = self.socket.into();
        listener
            .set_nonblocking(true)
            .expect("set the listener non-blocking");
        listener
    }
}

/// Reserve a loopback port that refuses connections; see [`RefusingPort`].
///
/// # Panics
/// Panics if a loopback TCP socket cannot be created or bound.
#[must_use]
pub fn refusing_port() -> RefusingPort {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).expect("create a TCP socket");
    let any: SocketAddr = "127.0.0.1:0".parse().expect("loopback address");
    socket.bind(&any.into()).expect("bind a loopback port");
    let addr = socket
        .local_addr()
        .expect("read the bound address")
        .as_socket()
        .expect("an IP socket address");
    RefusingPort { socket, addr }
}

/// A loopback HTTP endpoint that accepts every connection and closes it at
/// once, so a request to it fails immediately with a connection error.
///
/// Tests that need "the server is down" used to point at a closed port.
/// Linux and macOS refuse that connect in microseconds; Windows retransmits
/// the SYN and takes about two seconds, which turned every hook test that
/// posts to a dead server into a multi-second test. The listener thread lives
/// for the rest of the process, which for a test binary is short.
///
/// Where binding is denied (a sandbox without network), this falls back to
/// the closed reserved port, so such tests keep their old behaviour there
/// instead of failing on the helper.
pub fn dead_http_endpoint() -> String {
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
        return "http://127.0.0.1:1".to_string();
    };
    let Ok(addr) = listener.local_addr() else {
        return "http://127.0.0.1:1".to_string();
    };
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            drop(conn);
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

/// A temporary directory that no git checkout encloses.
///
/// The CLI decides whether a path belongs to a checkout by walking up to the
/// first `.git` entry, and `tempfile` creates its directories under
/// [`std::env::temp_dir`]. When that directory sits inside a checkout (a
/// `TMPDIR` inside a repository, or a stray `/tmp/.git`), every fixture a test
/// meant to be "outside any checkout" belongs to the enclosing one, and a test
/// that writes at the checkout root writes outside its own directory, where
/// tests running in parallel see each other's files. This uses the first base
/// with no `.git` at or above it: [`std::env::temp_dir`], then `/var/tmp` and
/// `/tmp` on Unix.
///
/// # Panics
/// Panics, naming every `.git` it found, when each candidate base is inside a
/// checkout, and when the directory cannot be created.
#[must_use]
pub fn tempdir_outside_any_checkout() -> tempfile::TempDir {
    let base = checkout_free_temp_base();
    tempfile::tempdir_in(base).unwrap_or_else(|error| {
        panic!(
            "create a temporary directory under {}: {error}",
            base.display()
        )
    })
}

/// Resolved once per process: every candidate costs a walk to the root.
fn checkout_free_temp_base() -> &'static Path {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    BASE.get_or_init(|| {
        let mut enclosing = Vec::new();
        for candidate in temp_base_candidates() {
            match enclosing_git_entry(&candidate) {
                Some(git) => enclosing.push(git),
                None if candidate.is_dir() => return candidate,
                None => {}
            }
        }
        panic!(
            "every temporary base is inside a git checkout ({enclosing:?}); \
             point TMPDIR at a directory outside any repository"
        )
    })
}

fn temp_base_candidates() -> Vec<PathBuf> {
    let mut candidates = vec![std::env::temp_dir()];
    if cfg!(unix) {
        candidates.extend([PathBuf::from("/var/tmp"), PathBuf::from("/tmp")]);
    }
    candidates
}

/// The first `.git` entry (directory, file or link) at or above `dir`, as
/// given or canonicalized: a symlinked temp root can hide a checkout on either
/// side.
fn enclosing_git_entry(dir: &Path) -> Option<PathBuf> {
    let canonical = dir.canonicalize().ok();
    std::iter::once(dir)
        .chain(canonical.as_deref())
        .flat_map(Path::ancestors)
        .map(|ancestor| ancestor.join(".git"))
        .find(|git| git.symlink_metadata().is_ok())
}

/// Set in the child [`rerun_with_empty_home`] spawns.
const EMPTY_HOME_CHILD_ENV: &str = "AI_MEMORY_TEST_EMPTY_HOME_CHILD";

/// Whether this process is a child that [`rerun_with_empty_home`] spawned.
#[must_use]
pub fn running_with_empty_home() -> bool {
    std::env::var_os(EMPTY_HOME_CHILD_ENV).is_some()
}

/// Run one test of the current test binary again, in a child process whose
/// home (`HOME`, `USERPROFILE` and `AI_MEMORY_HOME`) is an empty temporary
/// directory, and fail unless exactly that test passed there.
///
/// For a test that drives a code path reading the operator's home from the
/// live process environment, where a contributor's own `~/.ai-memory.toml`
/// would otherwise apply. Tests cannot change their own process environment
/// (`set_var` is `unsafe` in edition 2024, which the workspace forbids), so
/// the test re-runs itself in a child:
///
/// ```ignore
/// if !ai_memory_test_support::running_with_empty_home() {
///     return ai_memory_test_support::rerun_with_empty_home(concat!(
///         module_path!(),
///         "::this_test"
///     ));
/// }
/// ```
///
/// `test_path` is the full path `module_path!()` yields, crate name included.
///
/// # Panics
/// Panics with the child's output when it cannot start, fails, or did not
/// run exactly one test.
pub fn rerun_with_empty_home(test_path: &str) {
    let home = tempdir_outside_any_checkout();
    // libtest names a test by its path inside the crate.
    let name = test_path
        .split_once("::")
        .map_or(test_path, |(_, rest)| rest);
    let output = Command::new(std::env::current_exe().expect("locate the running test binary"))
        .args([name, "--exact", "--nocapture"])
        .env(EMPTY_HOME_CHILD_ENV, "1")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("AI_MEMORY_HOME", home.path())
        .output()
        .expect("start the test binary again");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{name} with an empty home:\nstdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
}

/// The first PowerShell on this machine that starts and exits cleanly,
/// preferring Windows PowerShell and falling back to PowerShell 7 (`pwsh`).
///
/// Resolved once per process: probing spawns a shell, and the tests that need
/// this spawn several themselves.
///
/// # Panics
/// Panics if neither executable runs. The tests that call this cannot pass
/// without one, so failing loudly beats a confusing spawn error later.
#[cfg(windows)]
pub fn powershell_exe() -> &'static str {
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    static RESOLVED: OnceLock<&'static str> = OnceLock::new();
    RESOLVED.get_or_init(|| {
        ["powershell.exe", "pwsh.exe"]
            .into_iter()
            .find(|exe| {
                Command::new(exe)
                    .args([
                        "-NoLogo",
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "exit 0",
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
            })
            .expect("PowerShell should be available")
    })
}
