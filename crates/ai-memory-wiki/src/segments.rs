//! Raw transcript segments that managed runs left for one session.
//!
//! `ai-memory run` writes every upload to
//! `<data_dir>/raw/workstreams/<workstream>/segments/<run>-<digest>.jsonl`
//! before the database takes the events. An upload whose events were all
//! known already leaves a file that no row points to, so a purge lists the
//! run's files instead of trusting the recorded paths.

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead as _;
use std::path::{Path, PathBuf};

use ai_memory_core::{ManagedRunId, SessionId, WorkstreamId};

/// Length of a run id in its text form, a hyphenated UUID.
const RUN_ID_LEN: usize = 36;

/// The raw segments a purge of one session reaches.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SessionSegments {
    /// Files that hold events of this session and of no other, relative to
    /// `<data_dir>/raw`.
    pub owned: Vec<String>,
    /// Files and directories that could not be read, or that also hold
    /// another session's events. They may still hold this session's text.
    pub unresolved: Vec<String>,
}

/// Find the segments of `session_id` among those `runs` wrote.
pub(crate) fn find(
    data_dir: &Path,
    session_id: SessionId,
    runs: &[(WorkstreamId, ManagedRunId)],
) -> SessionSegments {
    let raw = data_dir.join("raw");
    let mut by_workstream: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (workstream, run) in runs {
        by_workstream
            .entry(workstream.to_string())
            .or_default()
            .insert(run.to_string());
    }
    let mut found = SessionSegments::default();
    for (workstream, runs) in by_workstream {
        let dir = PathBuf::from("workstreams")
            .join(workstream)
            .join("segments");
        let entries = match std::fs::read_dir(raw.join(&dir)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                found.unresolved.push(portable(&dir));
                continue;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                found.unresolved.push(portable(&dir));
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            // The name starts with the run id. A crash can leave the
            // `.<run>-….tmp` a segment is first written to.
            let run = name.trim_start_matches('.').get(..RUN_ID_LEN);
            if !run.is_some_and(|run| runs.contains(run)) {
                continue;
            }
            let relative = portable(&dir.join(&name));
            match holds(&entry.path(), session_id) {
                Holds::OnlySession => found.owned.push(relative),
                Holds::OtherSessions => {}
                Holds::Unclear => found.unresolved.push(relative),
            }
        }
    }
    found.owned.sort();
    found.unresolved.sort();
    found.unresolved.dedup();
    found
}

/// Remove `relative` files under `<data_dir>/raw`. Returns how many are gone
/// and those that are not.
pub(crate) fn remove(data_dir: &Path, relative: &[String]) -> (u64, Vec<String>) {
    let mut deleted = 0;
    let mut failed = Vec::new();
    for path in relative {
        // `raw/` is outside the wiki tree, so no commit has to stage this.
        #[allow(clippy::disallowed_methods)]
        match std::fs::remove_file(data_dir.join("raw").join(path)) {
            Ok(()) => deleted += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(%path, %error, "session purge failed to remove a transcript segment");
                failed.push(path.clone());
            }
        }
    }
    (deleted, failed)
}

enum Holds {
    OnlySession,
    OtherSessions,
    Unclear,
}

fn holds(path: &Path, session_id: SessionId) -> Holds {
    let Ok(file) = std::fs::File::open(path) else {
        return Holds::Unclear;
    };
    let (mut this, mut other) = (false, false);
    for line in std::io::BufReader::new(file).split(b'\n') {
        let Ok(line) = line else {
            return Holds::Unclear;
        };
        if line.is_empty() {
            continue;
        }
        let event: Option<serde_json::Value> = serde_json::from_slice(&line).ok();
        match event
            .as_ref()
            .and_then(|event| event["native_session_id"].as_str())
        {
            Some(native) if SessionId::from_native(native) == session_id => this = true,
            Some(_) => other = true,
            None => return Holds::Unclear,
        }
    }
    match (this, other) {
        (true, false) => Holds::OnlySession,
        (true, true) => Holds::Unclear,
        (false, _) => Holds::OtherSessions,
    }
}

fn portable(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    fn line(native: &str) -> String {
        format!("{{\"native_session_id\":\"{native}\",\"content\":\"x\"}}\n")
    }

    #[test]
    fn only_files_that_hold_this_session_alone_are_owned() {
        let tmp = tempfile::tempdir().unwrap();
        let (workstream, run, other_run) = (
            WorkstreamId::new(),
            ManagedRunId::new(),
            ManagedRunId::new(),
        );
        let dir = format!("workstreams/{workstream}/segments");
        let raw = tmp.path().join("raw");
        std::fs::create_dir_all(raw.join(&dir)).unwrap();
        let write = |name: String, body: String| {
            std::fs::write(raw.join(&dir).join(&name), body).unwrap();
            format!("{dir}/{name}")
        };
        let owned = write(format!("{run}-1.jsonl"), line("mine").repeat(2));
        let leftover = write(format!(".{run}-{}.tmp", ManagedRunId::new()), line("mine"));
        let mixed = write(format!("{run}-2.jsonl"), line("mine") + &line("theirs"));
        let broken = write(format!("{run}-3.jsonl"), "{\"content\":\"cut".into());
        write(format!("{run}-4.jsonl"), line("theirs"));
        write(format!("{run}-5.jsonl"), String::new());
        write(format!("{other_run}-1.jsonl"), line("mine"));

        let mut expected = SessionSegments {
            owned: vec![leftover, owned],
            unresolved: vec![mixed, broken],
        };
        expected.owned.sort();
        expected.unresolved.sort();
        let found = find(
            tmp.path(),
            SessionId::from_native("mine"),
            &[(workstream, run)],
        );
        assert_eq!(found, expected);

        assert_eq!(remove(tmp.path(), &found.owned), (2, Vec::new()));
        assert_eq!(std::fs::read_dir(raw.join(&dir)).unwrap().count(), 5);
    }

    #[test]
    fn a_workstream_without_segments_holds_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let runs = [(WorkstreamId::new(), ManagedRunId::new())];
        assert_eq!(
            find(tmp.path(), SessionId::from_native("mine"), &runs),
            SessionSegments::default()
        );
    }
}
