//! The working directory Hermes recorded for a gateway session.
//!
//! A Hermes gateway runs every session's shell hooks from its own process, so
//! the payload `cwd` (`Path.cwd()`) and the inherited `TERMINAL_CWD` name the
//! gateway's directory whatever project the session works in
//! (NousResearch/hermes-agent#146570, still so in v1.0.8's
//! `agent/shell_hooks/wire.py`). The payload does carry the session id, and
//! Hermes records the workspace a session was created in as `sessions.cwd` in
//! its home's `state.db`
//! (<https://github.com/NousResearch/hermes-agent/blob/v1.0.8/apps/docs/content/en/developer-guide/session-storage.md>).
//! `sessions.id` and `sessions.cwd` are unchanged from v0.22.2 to v1.0.8, but
//! they are Hermes' own schema and not a contract with us. So the lookup is
//! read-only, bounded, and answers `None` for anything it does not recognize;
//! the caller then routes as it did without it.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use super::path_util::{hermes_home, is_hermes_profile_id};
use crate::config::RuntimeEnv;

/// Longest a hook waits for the whole lookup, filesystem included.
#[cfg(not(test))]
const LOOKUP_DEADLINE: Duration = Duration::from_millis(100);
// Give gateway routing tests room for CI scheduling. The blocked-worker
// test below supplies its own short deadline.
#[cfg(test)]
const LOOKUP_DEADLINE: Duration = Duration::from_secs(5);
/// Longest SQLite waits for a lock inside that deadline.
const BUSY_TIMEOUT: Duration = Duration::from_millis(40);
const MAX_SESSION_ID_BYTES: usize = 256;
const MAX_CWD_BYTES: usize = 4096;

/// What `get_active_profile_name` (`hermes_cli/profiles.py`) answers for a
/// home outside `~/.hermes`: the home itself, not a directory under
/// `profiles/`.
const CUSTOM_HOME_PROFILE: &str = "custom";

/// The home of the profile that fired an event: the root home for `default`,
/// `custom` or no name, else that profile's directory. `None` for a name that
/// is not a Hermes profile id, since the name comes from the payload.
fn profile_home(root: &Path, profile: Option<&str>) -> Option<PathBuf> {
    let Some(name) = profile.filter(|name| {
        *name != super::hook::HERMES_GATEWAY_HOST_PROFILE && *name != CUSTOM_HOME_PROFILE
    }) else {
        return Some(root.to_path_buf());
    };
    if !is_hermes_profile_id(name) {
        return None;
    }
    Some(named_profile_dir(root.to_path_buf(), name))
}

/// `<root>/profiles/<name>`, or `root` itself when it already is that
/// profile's home. The caller has checked `name` is a Hermes profile id.
pub(crate) fn named_profile_dir(root: PathBuf, name: &str) -> PathBuf {
    let in_own_home = root.file_name() == Some(std::ffi::OsStr::new(name))
        && root
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|parent| parent == "profiles");
    if in_own_home {
        root
    } else {
        root.join("profiles").join(name)
    }
}

/// The workspace Hermes recorded for `session_id`, when it exists here and
/// says something about the project.
///
/// Runs on its own thread so a stalled filesystem cannot hold the hook past
/// [`LOOKUP_DEADLINE`]; a late lookup is abandoned and dies with the process.
pub(crate) fn recorded_cwd(
    env: &RuntimeEnv,
    profile: Option<&str>,
    session_id: &str,
) -> Option<String> {
    if session_id.is_empty() || session_id.len() > MAX_SESSION_ID_BYTES {
        return None;
    }
    let root = hermes_home(env, env.home_dir().map(Path::new))?;
    let store_home = profile_home(&root, profile)?;
    let user_home = env.home_dir().map(PathBuf::from);
    let session_id = session_id.to_owned();
    lookup_before_deadline(LOOKUP_DEADLINE, move || {
        lookup(&root, &store_home, user_home.as_deref(), &session_id)
    })
}

fn lookup_before_deadline(
    budget: Duration,
    task: impl FnOnce() -> Option<String> + Send + 'static,
) -> Option<String> {
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("hermes-session-cwd".into())
        .spawn(move || {
            let _ = send.send(task());
        })
        .ok()?;
    receive.recv_timeout(budget).ok().flatten()
}

fn lookup(
    root: &Path,
    store_home: &Path,
    user_home: Option<&Path>,
    session_id: &str,
) -> Option<String> {
    let cwd = read_cwd(&store_path(root, store_home)?, session_id)?;
    let path = Path::new(&cwd);
    if !path.is_absolute() || !path.is_dir() {
        return None;
    }
    // A session opened without choosing a folder records wherever its client
    // started. Those directories name no project, so the operator's
    // `terminal.cwd` or profile marker keeps deciding for them.
    let recorded = path.canonicalize().ok()?;
    let names_no_project = recorded.parent().is_none()
        || [Some(root), Some(store_home), user_home]
            .into_iter()
            .flatten()
            .filter_map(|dir| dir.canonicalize().ok())
            .any(|dir| dir == recorded);
    (!names_no_project).then_some(cwd)
}

/// `state.db` in `store_home`, resolved, and only when it is a regular file
/// still inside the Hermes home, so neither a linked profile directory nor a
/// linked database leads the hook to a file elsewhere. SQLite itself refuses a
/// linked WAL, and `SQLITE_OPEN_NOFOLLOW` below covers a database swapped for a
/// link after this check.
fn store_path(root: &Path, store_home: &Path) -> Option<PathBuf> {
    let root = root.canonicalize().ok()?;
    let store = store_home.join("state.db").canonicalize().ok()?;
    (store.starts_with(&root) && store.is_file()).then_some(store)
}

/// The one `cwd` stored under exactly this session id. Any error (a locked,
/// corrupt or recovering store, a missing table or column, a value that is not
/// text) is a miss.
fn read_cwd(store: &Path, session_id: &str) -> Option<String> {
    let connection = Connection::open_with_flags(
        store,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    connection.busy_timeout(BUSY_TIMEOUT).ok()?;
    let mut statement = connection
        .prepare("SELECT cwd FROM sessions WHERE id = ?1 LIMIT 2")
        .ok()?;
    let mut rows = statement.query([session_id]).ok()?;
    let row = rows.next().ok()??;
    let cwd = row.get_ref(0).ok()?.as_str().ok()?;
    if cwd.is_empty() || cwd.len() > MAX_CWD_BYTES || cwd.contains('\0') {
        return None;
    }
    let cwd = cwd.to_owned();
    // `id` is the primary key today. If that ever changes, two rows for one
    // id say nothing about which session fired.
    rows.next().ok()?.is_none().then_some(cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "20261220_101500_ab12cd";

    /// The columns the lookup relies on, spelled as Hermes v1.0.8 declares
    /// them (`persistence/sqlite/_schema_ddl.py`).
    const SCHEMA: &str = "CREATE TABLE sessions (id TEXT PRIMARY KEY, \
        source TEXT NOT NULL, started_at REAL NOT NULL, cwd TEXT);";

    struct Fixture {
        _tmp: tempfile::TempDir,
        user_home: PathBuf,
        root: PathBuf,
        project: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let user_home = tmp.path().join("user");
            let root = user_home.join(".hermes");
            let project = user_home.join("work").join("repo");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::create_dir_all(&project).unwrap();
            Self {
                _tmp: tmp,
                user_home,
                root,
                project,
            }
        }

        fn lookup(&self) -> Option<String> {
            lookup(&self.root, &self.root, Some(&self.user_home), SESSION)
        }

        fn project(&self) -> Option<String> {
            Some(self.project.to_str().unwrap().to_owned())
        }
    }

    fn store(home: &Path, session: &str, cwd: Option<&Path>) -> Connection {
        let db = Connection::open(home.join("state.db")).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.execute_batch(SCHEMA).unwrap();
        insert(&db, session, cwd);
        db
    }

    fn insert(db: &Connection, session: &str, cwd: Option<&Path>) {
        db.execute(
            "INSERT INTO sessions (id, source, started_at, cwd) VALUES (?1, 'tui', 1.0, ?2)",
            rusqlite::params![session, cwd.map(|cwd| cwd.to_str().unwrap())],
        )
        .unwrap();
    }

    #[test]
    fn reads_the_recorded_directory_of_exactly_that_session() {
        let fx = Fixture::new();
        let other = fx.user_home.join("work").join("other");
        std::fs::create_dir_all(&other).unwrap();
        // The gateway keeps its connection open, so the row is in the WAL.
        let db = store(&fx.root, SESSION, Some(&fx.project));
        insert(&db, "20261220_101500_AB12CD", Some(&other));
        assert_eq!(fx.lookup(), fx.project());

        let look = |id: &str| lookup(&fx.root, &fx.root, Some(&fx.user_home), id);
        for id in ["20261220", "20261220_101500_ab12cd ", "%", "' OR 1=1 --"] {
            assert_eq!(look(id), None, "{id}");
        }
    }

    #[test]
    fn a_session_without_a_usable_directory_is_a_miss() {
        let fx = Fixture::new();
        let db = store(&fx.root, SESSION, None);
        assert_eq!(fx.lookup(), None, "messaging sessions record no cwd");
        let file = fx.project.join("file");
        std::fs::write(&file, "x").unwrap();
        let long = format!("/{}", "a".repeat(MAX_CWD_BYTES));
        for cwd in [
            "",
            "work/repo",
            "/no/such/directory/here",
            file.to_str().unwrap(),
            &long,
        ] {
            db.execute("UPDATE sessions SET cwd = ?1", [cwd]).unwrap();
            assert_eq!(fx.lookup(), None, "{cwd}");
        }
        db.execute("UPDATE sessions SET cwd = x'2f'", []).unwrap();
        assert_eq!(fx.lookup(), None, "a blob is not a path");
        // Control: the same row with a real project.
        db.execute("UPDATE sessions SET cwd = ?1", [fx.project().unwrap()])
            .unwrap();
        assert_eq!(fx.lookup(), fx.project());
    }

    /// The directories a client reports when nobody chose a workspace must not
    /// displace the operator's `terminal.cwd` or profile marker.
    #[test]
    fn a_directory_that_names_no_project_is_a_miss() {
        let fx = Fixture::new();
        let db = store(&fx.root, SESSION, None);
        let fs_root = fx.root.ancestors().last().unwrap().to_owned();
        for cwd in [&fx.user_home, &fx.root, &fs_root] {
            db.execute("UPDATE sessions SET cwd = ?1", [cwd.to_str().unwrap()])
                .unwrap();
            assert_eq!(fx.lookup(), None, "{}", cwd.display());
        }
    }

    /// A store this build does not understand turns the lookup off.
    #[test]
    fn an_unknown_or_broken_store_is_a_miss() {
        let fx = Fixture::new();
        assert_eq!(fx.lookup(), None, "no store");
        assert!(
            !fx.root.join("state.db").exists(),
            "the lookup never creates one"
        );
        for (name, schema) in [
            ("no table", "CREATE TABLE other (id TEXT);".to_owned()),
            (
                "renamed column",
                SCHEMA.replace("cwd TEXT", "workspace TEXT"),
            ),
            (
                "ambiguous id",
                format!(
                    "{} INSERT INTO sessions VALUES ('{SESSION}', 's', 1.0, '{}'), \
                     ('{SESSION}', 's', 1.0, '/');",
                    SCHEMA.replace("id TEXT PRIMARY KEY", "id TEXT"),
                    fx.project.to_str().unwrap()
                ),
            ),
        ] {
            let path = fx.root.join("state.db");
            let _ = std::fs::remove_file(&path);
            Connection::open(&path)
                .unwrap()
                .execute_batch(&schema)
                .unwrap();
            assert_eq!(fx.lookup(), None, "{name}");
        }
        std::fs::write(fx.root.join("state.db"), "not a database, just text").unwrap();
        assert_eq!(fx.lookup(), None, "corrupt");
    }

    #[test]
    fn a_blocked_lookup_is_a_miss_even_if_the_worker_would_find_a_directory() {
        let (release, blocked) = mpsc::channel::<()>();
        let result = lookup_before_deadline(Duration::from_millis(20), move || {
            // Bound the wait even if the caller stops enforcing the deadline.
            let _ = blocked.recv_timeout(Duration::from_secs(5));
            Some("late".to_owned())
        });
        drop(release);
        assert_eq!(result, None);
    }

    #[test]
    fn a_locked_store_is_a_miss_within_the_deadline() {
        let fx = Fixture::new();
        let db = store(&fx.root, SESSION, Some(&fx.project));
        db.pragma_update(None, "journal_mode", "DELETE").unwrap();
        assert_eq!(fx.lookup(), fx.project());
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let started = std::time::Instant::now();
        assert_eq!(fx.lookup(), None);
        // Far below rusqlite's own 5 s default, with room for a loaded host.
        assert!(started.elapsed() < Duration::from_secs(2));
        db.execute_batch("ROLLBACK").unwrap();
        assert_eq!(fx.lookup(), fx.project());
    }

    /// Adversarial: a link inside the Hermes home cannot point the hook at a
    /// database outside it, whichever component is linked.
    #[cfg(unix)]
    #[test]
    fn a_store_linked_out_of_the_hermes_home_is_refused() {
        use std::os::unix::fs::symlink;
        let fx = Fixture::new();
        let outside = fx.user_home.join("elsewhere");
        std::fs::create_dir_all(&outside).unwrap();
        drop(store(&outside, SESSION, Some(&fx.project)));

        symlink(outside.join("state.db"), fx.root.join("state.db")).unwrap();
        assert_eq!(fx.lookup(), None, "linked database");
        std::fs::remove_file(fx.root.join("state.db")).unwrap();

        std::fs::create_dir_all(fx.root.join("profiles")).unwrap();
        let profile = fx.root.join("profiles").join("work");
        symlink(&outside, &profile).unwrap();
        let look = |home: &Path| lookup(&fx.root, home, Some(&fx.user_home), SESSION);
        assert_eq!(look(&profile), None, "linked profile directory");

        // The main file is in the home, and only its WAL, which holds the row,
        // is a link. The same file beside a real copy of the WAL is the control.
        std::fs::remove_file(outside.join("state.db")).unwrap();
        let writer = store(&outside, SESSION, Some(&fx.project));
        let (db, wal) = (fx.root.join("state.db"), fx.root.join("state.db-wal"));
        std::fs::copy(outside.join("state.db"), &db).unwrap();
        symlink(outside.join("state.db-wal"), &wal).unwrap();
        assert_eq!(fx.lookup(), None, "linked WAL");
        std::fs::remove_file(&wal).unwrap();
        std::fs::copy(outside.join("state.db-wal"), &wal).unwrap();
        assert_eq!(fx.lookup(), fx.project(), "copied WAL");
        drop(writer);

        // Control: a home that is itself a link.
        let alias = fx.user_home.join("hermes-alias");
        symlink(&fx.root, &alias).unwrap();
        assert_eq!(
            lookup(&alias, &alias, Some(&fx.user_home), SESSION),
            fx.project()
        );
    }

    #[test]
    fn the_store_belongs_to_the_profile_that_fired() {
        let root = Path::new("/srv/hermes");
        let work = root.join("profiles").join("work");
        let home = |home: &str, profile| profile_home(Path::new(home), profile);
        for profile in [None, Some("default"), Some("custom")] {
            assert_eq!(home("/srv/hermes", profile).as_deref(), Some(root));
        }
        assert_eq!(home("/srv/hermes", Some("work")), Some(work.clone()));
        // Hermes 1.0 runs a routed profile's hooks with that profile's home.
        assert_eq!(home(work.to_str().unwrap(), Some("work")), Some(work));
        for name in ["../work", "work/..", "Upper", "", "a/b"] {
            assert_eq!(home("/srv/hermes", Some(name)), None, "{name}");
        }
    }
}
