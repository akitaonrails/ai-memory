//! Filesystem watcher with debouncing and a periodic reconciliation pass.
//!
//! Two parts work together:
//!
//! 1. **Debounced events** via [`notify`] and an event-driven `tokio::time`
//!    debouncer. When a markdown file under the wiki root is created or
//!    modified, we read it from disk, parse the frontmatter, and
//!    `reindex_page` against the store. Own-writes are absorbed by the
//!    store's sha256 short-circuit, so the loop terminates after one no-op
//!    reindex. Directory events trigger at most one walk per project in
//!    each batch. Windows parent-directory timestamp changes are ignored.
//! 2. **Reconciliation tick** every 300s walks the entire wiki tree and
//!    reindexes page markdown files (excluding `_meta.md`, bootstrap files,
//!    raw event ledgers, and symlinks). Catches any events the OS dropped
//!    (basic-memory #580 — file watchers go stale under FSEvents buffer
//!    overflow, hidden-dir globs, etc.). Hidden-directory paths are
//!    explicitly NOT skipped (#798 lesson). A file whose metadata matches
//!    the last pass that indexed it is skipped: reindexing it would be a
//!    no-op, and doing that for every page every tick kept a large wiki's
//!    server busy while idle (#1975).
//!
//! Deletions are not reconciled (see #929): the watcher only handles
//! create/modify events, so a page whose file disappears stays indexed until
//! `ai-memory delete-page` removes it explicitly.
//!
//! A reindexed page version — new file or rewrite alike — is embedded the
//! same way `write_page` embeds one, via `Wiki::embed_page_version` (#929):
//! before, only pages written through the API got embeddings, and a
//! watcher-driven rewrite's new version silently had none until a manual
//! `ai-memory embed`.
//!
//! The watcher never *writes* to disk — that loop would be unbounded.
//! External writes drive store updates; internal writes drive disk +
//! store updates via [`Wiki::write_page`].

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use ai_memory_core::{PageId, PagePath, ProjectId, WorkspaceId};
use notify::{EventKind, RecursiveMode, Watcher, event::ModifyKind};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::error::{WikiError, WikiResult};
use crate::wiki::Wiki;

/// Reconciliation tick interval.
pub const RECONCILE_INTERVAL: Duration = Duration::from_secs(300);

/// How recent a file's mtime or change time may be, relative to the start of
/// the reconcile pass that walked it, before the pass refuses to trust its
/// fingerprint (git's "racily clean" rule). A same-length edit landing after
/// the reindex read but inside the same timestamp tick leaves a fingerprint
/// identical to the recorded one; if its notify event was also dropped, the
/// skip would hide that edit until the file changed again. Any such edit
/// happens after the pass started, so its timestamp, truncated to the
/// filesystem's granularity, is at most one tick before the pass start. Five
/// seconds covers the coarsest common tick (FAT's 2 s; HFS+ and many SMB/NFS
/// servers use 1 s) with room for a few seconds of skew between this clock
/// and a network filesystem server's. The cost is one extra read, on the next
/// pass, of a file written in the last few seconds.
const RACY_FINGERPRINT_WINDOW: Duration = Duration::from_secs(5);

/// Debounce window for filesystem events.
pub const DEBOUNCE_WINDOW: Duration = Duration::from_millis(300);

/// Capacity of the bounded channel from the OS watcher callback to `run_loop`.
///
/// If a burst ever saturates this buffer, excess events are dropped with a
/// debug log and the periodic 300s reconciliation pass catches up.
const EVENT_CHANNEL_CAPACITY: usize = 4096;

/// Bounded grace period [`WatcherHandle::stop`] waits for the watcher task to
/// exit cooperatively before aborting it.
const WATCHER_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum changed fingerprints buffered within a single large project scope
/// before flushing an incremental upsert batch to SQLite.
const INCREMENTAL_FINGERPRINT_BATCH: usize = 256;

#[cfg(all(test, target_os = "macos"))]
type PlatformWatcher = notify::PollWatcher;
#[cfg(not(all(test, target_os = "macos")))]
type PlatformWatcher = notify::RecommendedWatcher;

/// Handle representing an active watcher; call [`Self::stop`] (or drop) to stop.
pub struct WatcherHandle {
    _watcher: Option<PlatformWatcher>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl WatcherHandle {
    /// Start watching `wiki.root()` recursively. Spawns one tokio task
    /// that debounces filesystem events on demand and runs the reconciliation
    /// timer.
    ///
    /// Events are attributed to their `(workspace_id, project_id)` by
    /// parsing the first two path segments as UUIDs. Events outside the
    /// `<ws_uuid>/<proj_uuid>/...` layout are silently ignored.
    ///
    /// # Errors
    /// Propagates any notify error encountered when installing the OS
    /// watcher.
    pub fn start(wiki: Wiki) -> WikiResult<Self> {
        Self::start_with_interval(wiki, RECONCILE_INTERVAL)
    }

    fn start_with_interval(wiki: Wiki, reconcile_interval: Duration) -> WikiResult<Self> {
        let (event_tx, event_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let wiki_root = wiki.root().to_path_buf();

        let mut watcher = PlatformWatcher::new(
            move |result: notify::Result<notify::Event>| match result {
                Ok(event) => {
                    if let Some(filtered) = filter_raw_event(&wiki_root, event)
                        && let Err(mpsc::error::TrySendError::Full(_)) = event_tx.try_send(filtered)
                    {
                        debug!(
                            "watcher event channel full; dropping event (reconcile will catch up)"
                        );
                    }
                }
                Err(e) => {
                    warn!(error = %e, "notify error");
                }
            },
            watcher_config(),
        )
        .map_err(|e| WikiError::Io(std::io::Error::other(e.to_string())))?;

        watcher
            .watch(wiki.root(), RecursiveMode::Recursive)
            .map_err(|e| WikiError::Io(std::io::Error::other(e.to_string())))?;

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(run_loop_with_interval(
            wiki,
            event_rx,
            shutdown_rx,
            reconcile_interval,
        ));

        Ok(Self {
            _watcher: Some(watcher),
            shutdown: Some(shutdown_tx),
            task: Some(task),
        })
    }

    /// Drop the OS watcher so new file notifications stop queueing and signal
    /// the background loop to halt in-flight reconciliation immediately.
    pub fn signal_stop(&mut self) {
        self._watcher.take();
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }

    /// Stop the OS watcher, signal cancellation, and await the background task
    /// within a bounded timeout before aborting if needed.
    pub async fn stop(&mut self) {
        self.signal_stop();
        if let Some(mut handle) = self.task.take()
            && tokio::time::timeout(WATCHER_STOP_TIMEOUT, &mut handle)
                .await
                .is_err()
        {
            warn!(
                timeout_secs = WATCHER_STOP_TIMEOUT.as_secs(),
                "wiki watcher task did not exit within stop timeout; aborting"
            );
            handle.abort();
            let _ = handle.await;
        }
    }

    /// Stop the watcher and wait for the event loop to drain.
    pub async fn shutdown(mut self) {
        self.stop().await;
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

struct ShutdownSignal {
    rx: Option<tokio::sync::oneshot::Receiver<()>>,
    triggered: bool,
}

impl ShutdownSignal {
    fn new(rx: tokio::sync::oneshot::Receiver<()>) -> Self {
        Self {
            rx: Some(rx),
            triggered: false,
        }
    }

    #[cfg(test)]
    fn never() -> Self {
        Self {
            rx: None,
            triggered: false,
        }
    }

    fn is_requested(&mut self) -> bool {
        if self.triggered {
            return true;
        }
        let Some(rx) = self.rx.as_mut() else {
            return false;
        };
        match rx.try_recv() {
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => false,
            Ok(()) | Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                self.rx = None;
                self.triggered = true;
                true
            }
        }
    }

    async fn recv(&mut self) {
        if self.triggered {
            return;
        }
        match self.rx.as_mut() {
            Some(rx) => {
                let _ = rx.await;
                self.rx = None;
                self.triggered = true;
            }
            None => std::future::pending().await,
        }
    }
}

fn watcher_config() -> notify::Config {
    let config = notify::Config::default();
    #[cfg(all(test, target_os = "macos"))]
    {
        // GitHub macOS runners have flaky FSEvents delivery for tempdir unit
        // tests. Use the polling backend there so the test covers our watcher
        // loop without depending on runner-specific FSEvents behavior.
        config.with_poll_interval(DEBOUNCE_WINDOW)
    }
    #[cfg(not(all(test, target_os = "macos")))]
    {
        config
    }
}

/// Drop non-actionable raw `notify` events at the OS callback boundary before
/// they cross into the async channel.
///
/// `notify`'s Linux inotify backend registers `WatchMask::OPEN` recursively on
/// the wiki root (including `.git/`), so every file read from reconciliation,
/// `read_page`, or git commits produces `EventKind::Access(_)`. Dropping those
/// and `.git/`-only paths here avoids waking the tokio task or arming a
/// debounce timer when nothing indexable changed.
fn filter_raw_event(wiki_root: &Path, event: notify::Event) -> Option<(EventKind, Vec<PathBuf>)> {
    if !matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) | EventKind::Other
    ) {
        return None;
    }
    let paths: Vec<PathBuf> = event
        .paths
        .into_iter()
        .filter(|path| !is_git_internal(wiki_root, path))
        .collect();
    if paths.is_empty() {
        return None;
    }
    Some((event.kind, paths))
}

// On Windows, notify maps FILE_ACTION_MODIFIED to Modify(Any) for both a
// saved file and the parent directory whose last-write time changed.
fn is_windows_generic_modify(kind: EventKind) -> bool {
    cfg!(windows) && kind == EventKind::Modify(ModifyKind::Any)
}

fn merge_event_kind(existing: EventKind, incoming: EventKind) -> EventKind {
    // A directory moved into the wiki may be modified in the same burst.
    // Its existing children need the walk triggered by the arrival event.
    if is_windows_generic_modify(incoming)
        && matches!(
            existing,
            EventKind::Create(_)
                | EventKind::Modify(ModifyKind::Name(notify::event::RenameMode::To))
        )
    {
        return existing;
    }
    match incoming {
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) | EventKind::Other => {
            incoming
        }
        _ => existing,
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingEntry {
    kind: EventKind,
    deadline: tokio::time::Instant,
}

/// Event-driven per-path debouncer owned by [`run_loop`].
///
/// No background polling thread runs: callers only arm a single
/// `tokio::time::Sleep` when [`Self::next_deadline`] returns `Some`.
#[derive(Debug, Default)]
struct PendingDebounce {
    entries: HashMap<PathBuf, PendingEntry>,
    // Keep one timer key per path so a large edit batch does not rescan
    // every pending path after each new notification.
    deadlines: BTreeSet<(tokio::time::Instant, PathBuf)>,
}

impl PendingDebounce {
    fn new() -> Self {
        Self::default()
    }

    fn record(&mut self, path: PathBuf, kind: EventKind, now: tokio::time::Instant) {
        let deadline = now + DEBOUNCE_WINDOW;
        if let Some(entry) = self.entries.get_mut(&path) {
            let old_key = (entry.deadline, path);
            self.deadlines.remove(&old_key);
            entry.kind = merge_event_kind(entry.kind, kind);
            entry.deadline = deadline;
            self.deadlines.insert((deadline, old_key.1));
        } else {
            self.entries
                .insert(path.clone(), PendingEntry { kind, deadline });
            self.deadlines.insert((deadline, path));
        }
    }

    fn next_deadline(&self) -> Option<tokio::time::Instant> {
        self.deadlines.first().map(|(deadline, _)| *deadline)
    }

    fn drain_ready(&mut self, now: tokio::time::Instant) -> Vec<(PathBuf, EventKind)> {
        let mut ready = Vec::new();
        while self.next_deadline().is_some_and(|deadline| deadline <= now)
            && let Some((_, path)) = self.deadlines.pop_first()
        {
            if let Some(entry) = self.entries.remove(&path) {
                ready.push((path, entry.kind));
            }
        }
        ready
    }
}

#[cfg(test)]
async fn run_loop(
    wiki: Wiki,
    rx: mpsc::Receiver<(EventKind, Vec<PathBuf>)>,
    shutdown: tokio::sync::oneshot::Receiver<()>,
) {
    run_loop_with_interval(wiki, rx, shutdown, RECONCILE_INTERVAL).await;
}

async fn run_loop_with_interval(
    wiki: Wiki,
    mut rx: mpsc::Receiver<(EventKind, Vec<PathBuf>)>,
    shutdown: tokio::sync::oneshot::Receiver<()>,
    reconcile_interval: Duration,
) {
    let mut shutdown = ShutdownSignal::new(shutdown);
    let mut tick = tokio::time::interval(reconcile_interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // First tick fires immediately; consume it so we don't reconcile at boot.
    tick.tick().await;

    // Track consecutive failures of the reconciliation pass so we can
    // surface a clear "watcher is degraded" event after a streak, in
    // addition to the per-failure error log. Without this, a broken
    // disk → store bridge can stay broken indefinitely with only a
    // line per 300s in the warn stream — easy to miss in busy logs.
    let mut consecutive_failures: u32 = 0;
    const DEGRADED_AFTER: u32 = 5;

    // Reconcile-delete safety net (#929, opt-in — see `MissingStreaks`):
    // per-`(workspace, project, path)` count of consecutive passes a
    // candidate page's file has looked missing. Lives here, not on `Wiki`,
    // for the same reason `consecutive_failures` does: it is this task's own
    // pass-to-pass memory, not shared server state.
    let mut missing_streaks: MissingStreaks = HashMap::new();
    let mut indexed_fingerprints: IndexedFingerprints = HashMap::new();
    let mut persisted_fingerprints: Option<IndexedFingerprints> = None;
    let mut fingerprints_seeded = false;
    let mut pending = PendingDebounce::new();

    loop {
        // Keep shutdown ahead of work without giving a busy receive queue
        // priority over the debounce or reconciliation timers.
        if shutdown.is_requested() {
            break;
        }
        let next_flush = pending.next_deadline();
        tokio::select! {
            () = shutdown.recv() => break,
            maybe_event = rx.recv() => {
                match maybe_event {
                    Some((kind, paths)) => {
                        let now = tokio::time::Instant::now();
                        for path in paths {
                            pending.record(path, kind, now);
                        }
                    }
                    None => break,
                }
            }
            _ = async {
                if let Some(deadline) = next_flush {
                    tokio::time::sleep_until(deadline).await;
                }
            }, if next_flush.is_some() => {
                let ready = pending.drain_ready(tokio::time::Instant::now());
                handle_ready_events(&wiki, ready, &mut shutdown).await;
            }
            _ = tick.tick() => {
                let first_seeded_pass = !fingerprints_seeded;
                if !fingerprints_seeded {
                    let seed_res = tokio::select! {
                        biased;
                        () = shutdown.recv() => None,
                        seeded = seed_fingerprints_from_store(&wiki, &mut indexed_fingerprints) => Some(seeded),
                    };
                    let Some(seeded) = seed_res else {
                        break;
                    };
                    persisted_fingerprints = seeded;
                    fingerprints_seeded = true;
                }
                if shutdown.is_requested() {
                    break;
                }
                let allow_cold_log = first_seeded_pass || persisted_fingerprints.is_none();
                match reconcile_and_persist_with_shutdown(
                    &wiki,
                    &mut missing_streaks,
                    &mut indexed_fingerprints,
                    &mut persisted_fingerprints,
                    std::time::SystemTime::now(),
                    &mut shutdown,
                    allow_cold_log,
                )
                .await
                {
                    Ok(stats) if stats.cancelled => break,
                    Ok(_) => {
                        if consecutive_failures > 0 {
                            tracing::info!(
                                prior_failures = consecutive_failures,
                                "reconciliation recovered after consecutive failures",
                            );
                            consecutive_failures = 0;
                        }
                    }
                    Err(_) if shutdown.is_requested() => break,
                    Err(e) => {
                        consecutive_failures += 1;
                        tracing::error!(
                            error = %e,
                            consecutive_failures,
                            "reconciliation failed",
                        );
                        if consecutive_failures == DEGRADED_AFTER {
                            tracing::error!(
                                consecutive_failures,
                                event = "watcher_degraded",
                                "wiki↔store reconciliation has failed {DEGRADED_AFTER} \
                                 times in a row; the disk and SQLite index may now be \
                                 out of sync. Investigate disk permissions, DB lock \
                                 contention, or filesystem health. The watcher will \
                                 keep retrying every {RECONCILE_INTERVAL:?}.",
                            );
                        }
                    }
                }
            }
        }
    }
    debug!("watcher shutting down");
}

/// Inside the wiki's own git directory or any nested git metadata: neither indexed nor reported.
fn is_git_internal(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|rel| {
        rel.components()
            .any(|c| ai_memory_core::is_git_reserved_component(&c.as_os_str().to_string_lossy()))
    })
}

async fn handle_ready_events(
    wiki: &Wiki,
    ready: Vec<(PathBuf, EventKind)>,
    shutdown: &mut ShutdownSignal,
) {
    // A directory scan walks its whole project. A tree copied into the
    // wiki can report many subdirectories in the same debounce flush.
    let mut scanned = HashSet::new();
    for (path, kind) in ready {
        if shutdown.is_requested() {
            break;
        }
        handle_event_with_shutdown(wiki, kind, &path, &mut scanned, shutdown).await;
    }
}

#[cfg(test)]
async fn handle_event(wiki: &Wiki, kind: EventKind, raw_path: &Path) {
    handle_ready_events(
        wiki,
        vec![(raw_path.to_owned(), kind)],
        &mut ShutdownSignal::never(),
    )
    .await;
}

async fn handle_event_with_shutdown(
    wiki: &Wiki,
    kind: EventKind,
    raw_path: &Path,
    scanned: &mut HashSet<PathBuf>,
    shutdown: &mut ShutdownSignal,
) {
    // Nothing to index, but the next auto-commit must stage it.
    if matches!(kind, EventKind::Remove(_)) {
        if !is_tempfile(raw_path) && !is_git_internal(wiki.root(), raw_path) {
            wiki.git().mark_written(raw_path);
        }
        return;
    }
    if !matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Other
    ) {
        return;
    }
    if is_git_internal(wiki.root(), raw_path) {
        return;
    }
    let metadata = match std::fs::symlink_metadata(raw_path) {
        Ok(metadata) => metadata,
        // A rename away from a watched path arrives as
        // `Modify(Name(RenameMode::From))`, not as a `Remove`, and its
        // path is already gone. Unreported, the next path-scoped commit
        // keeps the old blob in its tree, so a checkpoint taken in that
        // window records a page that no longer exists. Reporting a path
        // that was merely mid-rename is harmless: staging re-adds a file
        // that still exists.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !is_tempfile(raw_path) {
                wiki.git().mark_written(raw_path);
            }
            return;
        }
        // Likely a transient state (an atomic rename in flight).
        Err(_) => return,
    };
    let ft = metadata.file_type();
    if crate::confinement::is_link_like(&metadata) {
        return;
    }
    if ft.is_dir() {
        if is_windows_generic_modify(kind) {
            return;
        }
        let Some((ws, proj, proj_root)) = extract_project_dir_ids(wiki.root(), raw_path) else {
            return;
        };
        if !scanned.contains(&proj_root)
            && reindex_project_dir_with_shutdown(wiki, ws, proj, proj_root.clone(), shutdown).await
        {
            scanned.insert(proj_root);
        }
        return;
    }
    if !ft.is_file() || is_tempfile(raw_path) {
        return;
    }
    // Reported before the indexer's filters, which skip ledgers,
    // pending and non-markdown files.
    wiki.git().mark_written(raw_path);
    if !is_markdown(raw_path) {
        return;
    }
    let Some((ws, proj, page_path)) = extract_project_ids(wiki.root(), raw_path) else {
        return;
    };
    if wiki.validate_page_path(ws, proj, &page_path).is_err() {
        return;
    }
    if is_pending_path(&page_path) {
        return;
    }
    if is_reserved_page_file(raw_path, &page_path) {
        return;
    }
    let reindex_res = tokio::select! {
        biased;
        () = shutdown.recv() => return,
        res = wiki.reindex_page(ws, proj, page_path.clone()) => res,
    };
    match reindex_res {
        Ok(_) => debug!(path = %page_path, "reindexed via watcher"),
        Err(WikiError::Store(ai_memory_store::StoreError::SessionPurged(_))) => {
            debug!(path = %page_path, "ignoring event for a purged session page");
        }
        Err(WikiError::Store(
            ai_memory_store::StoreError::ReaderClosed | ai_memory_store::StoreError::WriterClosed,
        )) if shutdown.is_requested() => {}
        Err(e) => warn!(path = %page_path, error = %e, "watcher reindex failed"),
    }
}

/// Returns `false` if the scope was skipped or the directory walk failed.
#[cfg(test)]
async fn reindex_project_dir(
    wiki: &Wiki,
    ws: WorkspaceId,
    proj: ProjectId,
    proj_root: std::path::PathBuf,
) -> bool {
    reindex_project_dir_with_shutdown(wiki, ws, proj, proj_root, &mut ShutdownSignal::never()).await
}

async fn reindex_project_dir_with_shutdown(
    wiki: &Wiki,
    ws: WorkspaceId,
    proj: ProjectId,
    proj_root: std::path::PathBuf,
    shutdown: &mut ShutdownSignal,
) -> bool {
    if wiki.validate_project_root(ws, proj).is_err() {
        return false;
    }
    // Same orphan guard `reconcile` applies (#613), for the other way a
    // project directory reaches the indexer. A filesystem event on a rowless
    // directory would otherwise walk it and warn once per page, which is the
    // behaviour that pass was about — quieter here only because it needs an
    // event rather than firing every 300s. Checking once per directory also
    // saves walking a tree whose every page is going to fail scope resolution.
    //
    // Rows only, for the same reason `reconcile` uses this form: the guard
    // runs before `reindex_page` takes the mutation lock, so writing a
    // `_meta.md` here could land it in a directory a concurrent project move
    // is renaming away.
    let scope_res = tokio::select! {
        biased;
        () = shutdown.recv() => return false,
        res = wiki.ensure_project_scope_rows(ws, proj) => res,
    };
    if let Err(e) = scope_res {
        debug!(
            workspace = %ws,
            project = %proj,
            error = %e,
            "skipping directory event for a project directory with no store row",
        );
        return false;
    }
    let pages = match tokio::task::spawn_blocking(move || walk_markdown(&proj_root)).await {
        Ok(Ok(pages)) => pages,
        Ok(Err(e)) => {
            warn!(error = %e, "watcher directory walk failed");
            return false;
        }
        Err(e) => {
            warn!(error = %e, "watcher directory walk task failed");
            return false;
        }
    };

    for path in pages {
        if shutdown.is_requested() {
            break;
        }
        let reindex_res = tokio::select! {
            biased;
            () = shutdown.recv() => break,
            res = wiki.reindex_page(ws, proj, path.clone()) => res,
        };
        match reindex_res {
            Ok(_) => debug!(path = %path, "reindexed via watcher directory event"),
            Err(WikiError::Store(ai_memory_store::StoreError::SessionPurged(_))) => {
                debug!(path = %path, "skipping a purged session page");
            }
            Err(WikiError::Store(
                ai_memory_store::StoreError::ReaderClosed
                | ai_memory_store::StoreError::WriterClosed,
            )) if shutdown.is_requested() => break,
            Err(e) => warn!(path = %path, error = %e, "watcher directory reindex failed"),
        }
    }
    true
}

/// Outcome of one reconciliation pass, for the caller's telemetry and tests.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ReconcileStats {
    /// Pages successfully (re)indexed from resolvable project directories.
    pub indexed: usize,
    /// Project directories present on disk that the store has no row for.
    /// These are skipped wholesale rather than failing scope resolution on
    /// every page, every pass, forever (see #613).
    pub skipped_orphans: usize,
    /// Session pages left on disk by a purge whose file cleanup failed, and
    /// deliberately not re-indexed (#701).
    pub skipped_purged_sessions: usize,
    /// Pages tombstoned by the reconcile-delete safety net (#929) after their
    /// file was missing on two consecutive passes. Always `0` unless
    /// `[maintenance] reconcile_tombstones_deleted_pages` is enabled.
    pub tombstoned_missing: usize,
    /// Scopes where the reconcile-delete circuit breaker tripped this pass
    /// (design item #4) — too many candidates looked missing at once, so
    /// nothing in that scope was tombstoned or counted toward a streak.
    pub circuit_broken_scopes: usize,
    /// Pages not reindexed because their file is unchanged since the pass
    /// that last indexed it (#1975).
    pub skipped_unchanged: usize,
    /// Whether shutdown halted this pass before every scope finished.
    pub cancelled: bool,
}

/// What a file looked like when a reconcile pass last indexed it. Equal
/// fingerprints mean the bytes on disk are the ones already in the store, so
/// the pass can skip the read, parse and store round trips for that page.
///
/// The inode and change time catch what length and mtime alone can miss: an
/// atomic tmp+rename save gets a new inode, and any content write or
/// `touch -m` back to an old mtime moves the change time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileFingerprint {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileFingerprint {
    /// `None` when the platform reports no mtime: such a file is reindexed
    /// on every pass, as before, rather than skipped on weaker evidence.
    fn of(metadata: &std::fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok()?,
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    /// True when the file's mtime (or, on unix, change time) is too close to
    /// `pass_started`, or after it, for an equal fingerprint to prove the
    /// file unchanged. See [`RACY_FINGERPRINT_WINDOW`].
    fn is_racy(&self, pass_started: std::time::SystemTime) -> bool {
        let Some(threshold) = pass_started.checked_sub(RACY_FINGERPRINT_WINDOW) else {
            return true;
        };
        if self.modified >= threshold {
            return true;
        }
        #[cfg(unix)]
        {
            let threshold_nanos = match threshold.duration_since(std::time::UNIX_EPOCH) {
                Ok(since_epoch) => since_epoch.as_nanos() as i128,
                Err(before_epoch) => -(before_epoch.duration().as_nanos() as i128),
            };
            let changed_nanos =
                i128::from(self.changed.0) * 1_000_000_000 + i128::from(self.changed.1);
            if changed_nanos >= threshold_nanos {
                return true;
            }
        }
        false
    }

    fn to_row(
        self,
        workspace_id: WorkspaceId,
        project_id: ProjectId,
        path: PagePath,
    ) -> ai_memory_store::WikiFileFingerprintRow {
        let (mtime_secs, mtime_nanos) = system_time_to_unix(self.modified);
        #[cfg(unix)]
        let (inode, ctime_secs, ctime_nanos) = (self.inode, self.changed.0, self.changed.1);
        #[cfg(not(unix))]
        let (inode, ctime_secs, ctime_nanos) = (0, 0, 0);
        ai_memory_store::WikiFileFingerprintRow {
            workspace_id,
            project_id,
            path,
            file_len: self.len,
            mtime_secs,
            mtime_nanos,
            inode,
            ctime_secs,
            ctime_nanos,
        }
    }

    fn from_row(row: &ai_memory_store::WikiFileFingerprintRow) -> Option<Self> {
        let modified = unix_to_system_time(row.mtime_secs, row.mtime_nanos)?;
        Some(Self {
            len: row.file_len,
            modified,
            #[cfg(unix)]
            inode: row.inode,
            #[cfg(unix)]
            changed: (row.ctime_secs, row.ctime_nanos),
        })
    }
}

fn system_time_to_unix(t: std::time::SystemTime) -> (i64, u32) {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (
            i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            d.subsec_nanos(),
        ),
        Err(e) => {
            let d = e.duration();
            let secs = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
            if d.subsec_nanos() == 0 {
                (-secs, 0)
            } else {
                (-secs - 1, 1_000_000_000 - d.subsec_nanos())
            }
        }
    }
}

fn unix_to_system_time(secs: i64, nanos: u32) -> Option<std::time::SystemTime> {
    if secs >= 0 {
        std::time::UNIX_EPOCH.checked_add(Duration::new(secs as u64, nanos))
    } else {
        let abs_secs = secs.unsigned_abs();
        if nanos == 0 {
            std::time::UNIX_EPOCH.checked_sub(Duration::from_secs(abs_secs))
        } else {
            std::time::UNIX_EPOCH.checked_sub(Duration::new(abs_secs - 1, 1_000_000_000 - nanos))
        }
    }
}

/// Per-`(workspace, project, path)` fingerprint of each file as of the
/// reconcile pass that last indexed it successfully, owned by `run_loop`
/// across ticks like [`MissingStreaks`]. Each pass rebuilds it from the files
/// it walked, so a deleted file or an orphaned project drops out.
type IndexedFingerprints = HashMap<(WorkspaceId, ProjectId, PagePath), FileFingerprint>;

/// A page file found by [`walk_markdown_partial`], with its fingerprint.
pub(crate) type WalkedPage = (PagePath, Option<FileFingerprint>);

/// Per-`(workspace, project, path)` streak of consecutive reconcile passes a
/// candidate page's file has looked missing, plus the [`PageId`] last
/// observed missing (so a path superseded by a new version between passes
/// restarts its streak rather than crediting the old version's absence to
/// the new one). Design item #5 requires two consecutive passes before a
/// tombstone is even attempted; this is that memory, owned by the watcher's
/// `run_loop` across ticks the same way `consecutive_failures` is.
type MissingStreaks = HashMap<(WorkspaceId, ProjectId, PagePath), (PageId, u32)>;

/// Reconcile-delete circuit breaker (design item #4): absolute floor. Even a
/// scope where every one of a handful of candidates looks "missing" must
/// clear this many before the breaker can trip — a two- or three-page
/// project isn't permanently blocked from ever tombstoning a real deletion
/// just because 100% of a tiny candidate set matches.
const RECONCILE_DELETE_BREAKER_MIN_CANDIDATES: usize = 3;

/// Reconcile-delete circuit breaker (design item #4): fraction floor, applied
/// alongside the absolute floor above. Half (or more) of a scope's candidate
/// pages vanishing inside one 300s reconcile window is far more likely a
/// walk/mount problem — an unmounted volume, a git checkout mid-walk, a
/// project directory being renamed — than that many genuine deletions
/// landing in the same pass, so the pass is treated as suspect and nothing
/// in that scope is tombstoned this round.
const RECONCILE_DELETE_BREAKER_FRACTION: f64 = 0.5;

/// The missing-candidate count strictly above which the circuit breaker
/// trips, for a scope with `total_candidates` walk-eligible pages tracked
/// before the walk ran this pass.
fn reconcile_delete_breaker_threshold(total_candidates: usize) -> usize {
    #[allow(clippy::cast_precision_loss)]
    let total = total_candidates as f64;
    let fraction_floor = (total * RECONCILE_DELETE_BREAKER_FRACTION).ceil();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let fraction_floor = fraction_floor as usize;
    fraction_floor.max(RECONCILE_DELETE_BREAKER_MIN_CANDIDATES)
}

/// Whether `path` is a shape [`walk_markdown`] could ever have returned,
/// applied to a DB row instead of a filesystem entry (design item #1).
///
/// `bootstrap.md`, `_meta.md`, and `_pending/` sidecars are indexed rows the
/// walk structurally never returns, so their absence from a walk's page list
/// proves nothing about whether their file still exists — without this
/// filter every one of them would look "missing" on every single pass.
/// The walk also skips non-Markdown and temporary files. Counting live rows
/// with those names as missing can trip the circuit breaker for the scope.
///
/// More conservative than the walk's own ledger check
/// ([`is_reserved_page_file`]), which reads a candidate ledger file's first
/// line to tell a real hook ledger from an ordinary page that merely happens
/// to be named `log.md`. Here the file is gone by definition — there is
/// nothing left to read — so any `log.md` / `log-YYYY-MM.md`-shaped path is
/// excluded from candidacy unconditionally, erring toward never tombstoning
/// rather than guessing.
///
/// `sessions/<id>.md` pages are excluded too, for an unrelated reason (#929
/// review, B2): a same-workspace `move-session` re-home updates the store
/// row's `(workspace_id, project_id)` but deliberately does not move the
/// file (the wiki layer skips that on purpose — see `Wiki::move_session_page`
/// and its callers), so a session summary page can have a perfectly correct,
/// live DB row with no file at its *new* scope. That is a separate,
/// pre-existing bug in `move-session`'s file relocation, not fixed here —
/// but this mechanism would otherwise read that gap as "the file was
/// deleted" and tombstone a real, live page. This safety net is meant for
/// OKF-imported content pages (concepts, decisions, gotchas — the paths
/// #929's own repro used), never session-summary pages, so the whole shape
/// is excluded until `move-session` is fixed to relocate the file too
/// (tracked as a follow-up).
fn could_have_been_walked(path: &PagePath) -> bool {
    let file = Path::new(path.as_str());
    if !is_markdown(file) || is_tempfile(file) || is_pending_path(path) {
        return false;
    }
    if is_manifest_filename(path) || path.as_str() == "bootstrap.md" {
        return false;
    }
    if crate::wiki::session_id_for_page(path).is_some() {
        return false;
    }
    if crate::ledger::is_log_ledger_filename(path) {
        return false;
    }
    true
}

/// The reconcile-delete safety net (#929, design items #1–#6) for one
/// project scope, run after that scope's walk has completed. No-op unless
/// `[maintenance] reconcile_tombstones_deleted_pages` is enabled.
///
/// `pre_walk_snapshot` must have been taken from the store *before*
/// `walked`'s walk started (design item #2) — that ordering is what makes a
/// page written via the API mid-walk safe: it is either absent from the
/// snapshot (never a candidate) or present in `walked` (found on disk), and
/// either way it can never look like a deletion.
#[allow(clippy::too_many_arguments)]
async fn reconcile_missing_pages(
    wiki: &Wiki,
    ws: WorkspaceId,
    proj: ProjectId,
    pre_walk_snapshot: &[(PageId, PagePath)],
    walked: &HashSet<PagePath>,
    walk_partial: bool,
    streaks: &mut MissingStreaks,
    stats: &mut ReconcileStats,
) {
    // A page found on disk this pass can never contribute to a future
    // tombstone from an earlier streak — clear it regardless of what happens
    // to the rest of this scope below. This runs even on a partial walk
    // (S1, #929 review): only ABSENCE evidence from a partial walk is
    // suspect (design item #3, below) — presence evidence a partial walk DID
    // manage to observe is exactly as trustworthy as any other pass's, and
    // losing it would needlessly re-arm a streak the page had already
    // cleared. The same holds when the snapshot is empty because its store
    // read failed, so this comes before that early return.
    streaks.retain(|(w, p, path), _| !(*w == ws && *p == proj && walked.contains(path)));

    if pre_walk_snapshot.is_empty() {
        return;
    }

    if walk_partial {
        // Design item #3: a `NotFound` anywhere in this scope's walk (a
        // vanished subdirectory, or the whole project directory) means some
        // branch of the tree was unreadable rather than every page under it
        // having actually been deleted one by one. Skip NEW missing-page
        // evidence for this pass — streaks for pages already missing before
        // this pass are left exactly as they were (neither incremented nor
        // cleared), so a later, complete pass still needs its own two
        // consecutive observations before anything is tombstoned.
        debug!(
            workspace = %ws,
            project = %proj,
            "reconcile-delete: partial walk this pass (a directory was unreadable); not \
             treating this scope's absent pages as new deletion evidence",
        );
        return;
    }

    let missing: Vec<&(PageId, PagePath)> = pre_walk_snapshot
        .iter()
        .filter(|(_, p)| !walked.contains(p))
        .collect();
    if missing.is_empty() {
        return;
    }

    // Design item #4: circuit breaker. A suspect pass makes zero progress
    // toward the two-pass threshold for any of its candidates — not just
    // "don't tombstone yet", but "don't count this pass at all" — so a
    // walk/mount blip can never contribute half of the two observations a
    // real deletion needs.
    //
    // S3 (#929 review): an empty `walked` set with a non-empty snapshot is
    // ALWAYS suspect, regardless of the `max(3, 50%)` math below — that
    // fraction still has a floor of `RECONCILE_DELETE_BREAKER_MIN_CANDIDATES`,
    // so a scope with only one or two tracked candidates could have every
    // single one look missing without ever tripping the percentage breaker.
    // "the walk found NOTHING at all" is exactly the "directory exists but
    // came back empty" mount-failure signature (an unmounted volume, a
    // bind-mount that briefly resolves to an empty stub) that the threshold
    // alone would miss for a small scope.
    let threshold = reconcile_delete_breaker_threshold(pre_walk_snapshot.len());
    let empty_walk_is_suspect = walked.is_empty();
    if missing.len() > threshold || empty_walk_is_suspect {
        tracing::warn!(
            workspace = %ws,
            project = %proj,
            missing = missing.len(),
            total_candidates = pre_walk_snapshot.len(),
            threshold,
            empty_walk = empty_walk_is_suspect,
            "reconcile-delete: circuit breaker tripped — treating this as a walk/mount \
             problem rather than that many genuine deletions in one pass; nothing in this \
             scope is tombstoned or counted toward a streak this round",
        );
        stats.circuit_broken_scopes += 1;
        return;
    }

    for (id, path) in missing {
        let key = (ws, proj, path.clone());
        let streak = streaks.entry(key.clone()).or_insert((*id, 0));
        if streak.0 != *id {
            // A different page version now occupies this path than the one
            // whose absence started this streak (e.g. recreated then
            // rewritten between passes) — restart rather than credit the old
            // version's absence to the new one.
            *streak = (*id, 0);
        }
        streak.1 += 1;
        if streak.1 < 2 {
            continue;
        }
        // Missing on two consecutive passes: attempt the tombstone. Whatever
        // the outcome, drop the streak — a page still missing after this
        // starts a fresh streak next pass rather than retrying every tick.
        streaks.remove(&key);
        match wiki
            .tombstone_missing_page_if_latest(ws, proj, path, *id)
            .await
        {
            Ok(true) => {
                stats.tombstoned_missing += 1;
                tracing::info!(
                    workspace = %ws,
                    project = %proj,
                    path = %path,
                    "reconcile-delete: tombstoned a page whose file was missing on two \
                     consecutive reconcile passes",
                );
            }
            Ok(false) => {
                debug!(
                    workspace = %ws,
                    project = %proj,
                    path = %path,
                    "reconcile-delete: tombstone candidate skipped (page changed, or its file \
                     reappeared before the final recheck)",
                );
            }
            Err(e) => {
                warn!(
                    workspace = %ws,
                    project = %proj,
                    path = %path,
                    error = %e,
                    "reconcile-delete: tombstone attempt failed",
                );
            }
        }
    }
}

/// Load persisted fingerprints from the store into `indexed_fingerprints`.
///
/// Returns `Some(baseline)` when the load succeeds so subsequent ticks can
/// persist O(changed) deltas against that known store state, or `None` when
/// loading fails (or encounters a row that cannot be decoded) so the next
/// successful reconcile falls back to a full replacement.
async fn seed_fingerprints_from_store(
    wiki: &Wiki,
    indexed_fingerprints: &mut IndexedFingerprints,
) -> Option<IndexedFingerprints> {
    match wiki.load_file_fingerprints().await {
        Ok(rows) => {
            let mut all_valid = true;
            for row in rows {
                if let Some(fp) = FileFingerprint::from_row(&row) {
                    indexed_fingerprints.insert((row.workspace_id, row.project_id, row.path), fp);
                } else {
                    all_valid = false;
                }
            }
            all_valid.then(|| indexed_fingerprints.clone())
        }
        Err(error) => {
            warn!(%error, "failed to load persisted wiki file fingerprints; starting cold");
            None
        }
    }
}

async fn flush_fingerprint_upserts(
    wiki: &Wiki,
    ws: WorkspaceId,
    proj: ProjectId,
    batch_upserts: &mut Vec<(PagePath, FileFingerprint)>,
    indexed_fingerprints: &mut IndexedFingerprints,
    persisted_fingerprints: &mut Option<IndexedFingerprints>,
) -> bool {
    if batch_upserts.is_empty() {
        return true;
    }
    let pending = std::mem::take(batch_upserts);
    for (path, fp) in &pending {
        indexed_fingerprints.insert((ws, proj, path.clone()), *fp);
    }
    let rows: Vec<_> = pending
        .iter()
        .map(|(path, fp)| fp.to_row(ws, proj, path.clone()))
        .collect();
    match wiki.apply_file_fingerprint_delta(rows, Vec::new()).await {
        Ok(()) => {
            if let Some(baseline) = persisted_fingerprints.as_mut() {
                for (path, fp) in pending {
                    baseline.insert((ws, proj, path), fp);
                }
            }
            true
        }
        Err(error) => {
            warn!(%error, "failed to persist wiki file fingerprints");
            false
        }
    }
}

async fn persist_scope_fingerprint_changes(
    wiki: &Wiki,
    ws: WorkspaceId,
    proj: ProjectId,
    scope_fingerprints: &HashMap<PagePath, FileFingerprint>,
    batch_upserts: &mut Vec<(PagePath, FileFingerprint)>,
    persisted_fingerprints: &mut Option<IndexedFingerprints>,
) -> bool {
    match persisted_fingerprints.as_mut() {
        Some(baseline) => {
            batch_upserts.clear();
            let mut upserts = Vec::new();
            for (path, fp) in scope_fingerprints {
                if baseline.get(&(ws, proj, path.clone())) != Some(fp) {
                    upserts.push(fp.to_row(ws, proj, path.clone()));
                }
            }
            let deletes: Vec<(WorkspaceId, ProjectId, PagePath)> = baseline
                .keys()
                .filter(|(k_ws, k_proj, k_path)| {
                    (*k_ws, *k_proj) == (ws, proj) && !scope_fingerprints.contains_key(k_path)
                })
                .cloned()
                .collect();
            if upserts.is_empty() && deletes.is_empty() {
                return true;
            }
            match wiki
                .apply_file_fingerprint_delta(upserts, deletes.clone())
                .await
            {
                Ok(()) => {
                    for key in deletes {
                        baseline.remove(&key);
                    }
                    for (path, fp) in scope_fingerprints {
                        baseline.insert((ws, proj, path.clone()), *fp);
                    }
                    true
                }
                Err(error) => {
                    warn!(%error, "failed to persist wiki file fingerprints");
                    false
                }
            }
        }
        None => {
            if batch_upserts.is_empty() {
                return true;
            }
            let rows: Vec<_> = std::mem::take(batch_upserts)
                .into_iter()
                .map(|(path, fp)| fp.to_row(ws, proj, path))
                .collect();
            match wiki.apply_file_fingerprint_delta(rows, Vec::new()).await {
                Ok(()) => true,
                Err(error) => {
                    warn!(%error, "failed to persist wiki file fingerprints");
                    false
                }
            }
        }
    }
}

async fn persist_unvisited_or_fallback_fingerprints(
    wiki: &Wiki,
    visited_valid_scopes: &HashSet<(WorkspaceId, ProjectId)>,
    indexed_fingerprints: &IndexedFingerprints,
    persisted_fingerprints: &mut Option<IndexedFingerprints>,
) {
    match persisted_fingerprints.as_mut() {
        Some(baseline) => {
            let deletes: Vec<(WorkspaceId, ProjectId, PagePath)> = baseline
                .keys()
                .filter(|(ws, proj, _)| !visited_valid_scopes.contains(&(*ws, *proj)))
                .cloned()
                .collect();
            if deletes.is_empty() {
                return;
            }
            match wiki
                .apply_file_fingerprint_delta(Vec::new(), deletes.clone())
                .await
            {
                Ok(()) => {
                    for key in deletes {
                        baseline.remove(&key);
                    }
                }
                Err(error) => {
                    warn!(%error, "failed to persist wiki file fingerprints");
                }
            }
        }
        None => {
            let rows: Vec<_> = indexed_fingerprints
                .iter()
                .map(|((ws, proj, path), fp)| fp.to_row(*ws, *proj, path.clone()))
                .collect();
            match wiki.replace_file_fingerprints(rows).await {
                Ok(()) => {
                    *persisted_fingerprints = Some(indexed_fingerprints.clone());
                }
                Err(error) => {
                    warn!(%error, "failed to persist wiki file fingerprints");
                }
            }
        }
    }
}

#[cfg(test)]
async fn reconcile_and_persist_at(
    wiki: &Wiki,
    missing_streaks: &mut MissingStreaks,
    indexed_fingerprints: &mut IndexedFingerprints,
    persisted_fingerprints: &mut Option<IndexedFingerprints>,
    pass_started: std::time::SystemTime,
) -> WikiResult<ReconcileStats> {
    reconcile_and_persist_with_shutdown(
        wiki,
        missing_streaks,
        indexed_fingerprints,
        persisted_fingerprints,
        pass_started,
        &mut ShutdownSignal::never(),
        persisted_fingerprints.is_none(),
    )
    .await
}

async fn reconcile_and_persist_with_shutdown(
    wiki: &Wiki,
    missing_streaks: &mut MissingStreaks,
    indexed_fingerprints: &mut IndexedFingerprints,
    persisted_fingerprints: &mut Option<IndexedFingerprints>,
    pass_started: std::time::SystemTime,
    shutdown: &mut ShutdownSignal,
    allow_cold_log: bool,
) -> WikiResult<ReconcileStats> {
    reconcile_core(
        wiki,
        missing_streaks,
        indexed_fingerprints,
        Some(persisted_fingerprints),
        pass_started,
        shutdown,
        allow_cold_log,
    )
    .await
}

#[cfg(test)]
async fn reconcile(
    wiki: &Wiki,
    missing_streaks: &mut MissingStreaks,
    indexed_fingerprints: &mut IndexedFingerprints,
) -> WikiResult<ReconcileStats> {
    reconcile_at(
        wiki,
        missing_streaks,
        indexed_fingerprints,
        std::time::SystemTime::now(),
    )
    .await
}

/// [`reconcile`] with the pass start time injected, so tests can age a
/// file's timestamps past [`RACY_FINGERPRINT_WINDOW`] without sleeping.
#[cfg(test)]
async fn reconcile_at(
    wiki: &Wiki,
    missing_streaks: &mut MissingStreaks,
    indexed_fingerprints: &mut IndexedFingerprints,
    pass_started: std::time::SystemTime,
) -> WikiResult<ReconcileStats> {
    reconcile_core(
        wiki,
        missing_streaks,
        indexed_fingerprints,
        None,
        pass_started,
        &mut ShutdownSignal::never(),
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_core(
    wiki: &Wiki,
    missing_streaks: &mut MissingStreaks,
    indexed_fingerprints: &mut IndexedFingerprints,
    mut persisted_fingerprints: Option<&mut Option<IndexedFingerprints>>,
    pass_started: std::time::SystemTime,
    shutdown: &mut ShutdownSignal,
    allow_cold_log: bool,
) -> WikiResult<ReconcileStats> {
    if shutdown.is_requested() {
        return Ok(ReconcileStats {
            cancelled: true,
            ..ReconcileStats::default()
        });
    }
    let pass_timer = std::time::Instant::now();
    let root = wiki.root().to_path_buf();
    // Walk all per-project subdirectories: <ws_uuid>/<proj_uuid>/
    let scope_dirs = tokio::task::spawn_blocking(move || walk_scope_dirs(&root))
        .await
        .map_err(|e| WikiError::Io(std::io::Error::other(e.to_string())))??;

    let scope_count = scope_dirs.projects.len();
    let is_cold = allow_cold_log
        && persisted_fingerprints
            .as_deref()
            .is_some_and(|p| p.as_ref().is_none_or(HashMap::is_empty))
        && scope_count > 0;
    if is_cold {
        tracing::info!(
            scopes = scope_count,
            "starting cold wiki watcher reconciliation"
        );
    }

    let tombstones_enabled = wiki.reconcile_tombstones_deleted_pages();
    let mut stats = ReconcileStats::default();
    let mut visited_valid_scopes: HashSet<(WorkspaceId, ProjectId)> =
        HashSet::with_capacity(scope_count);
    for (ws, proj, proj_root) in scope_dirs.projects {
        if shutdown.is_requested() {
            stats.cancelled = true;
            break;
        }
        // The directory name parses as a valid UUID pair, but that does not
        // mean the store knows the project. An orphan directory (e.g. a shell
        // the OKF migration seeded an index.md into, or a leftover from older
        // history) can never reconcile: every page in it fails scope
        // resolution identically on every pass. Check the scope once per
        // directory and skip the whole thing at debug, instead of warning per
        // page indefinitely. If the row later appears (project recreated), the
        // check passes and the directory indexes normally on the next pass.
        // Rows only: reconcile runs outside the mutation guard, so it must
        // not write a `_meta.md` into a directory a concurrent project move
        // may be renaming away. These directories already have their
        // manifests — written with their first page, or by the backfill.
        let scope_check = tokio::select! {
            biased;
            () = shutdown.recv() => {
                stats.cancelled = true;
                break;
            }
            res = wiki.ensure_project_scope_rows(ws, proj) => res,
        };
        if let Err(e) = scope_check {
            if shutdown.is_requested() {
                stats.cancelled = true;
                break;
            }
            debug!(
                workspace = %ws,
                project = %proj,
                error = %e,
                "skipping reconcile for a project directory with no store row",
            );
            stats.skipped_orphans += 1;
            continue;
        }

        // Design item #2: snapshot the store's `is_latest = 1` pages for this
        // scope BEFORE the walk runs, not after — see `reconcile_missing_pages`.
        // Filtered to paths the walk could ever return, so reserved/pending
        // rows are never candidates (design item #1). A snapshot failure
        // disables the safety net for this scope this pass only; it never
        // blocks the ordinary reindex below.
        let pre_walk_snapshot = if tombstones_enabled {
            let snapshot_res = tokio::select! {
                biased;
                () = shutdown.recv() => {
                    stats.cancelled = true;
                    break;
                }
                res = wiki.latest_page_ids(ws, proj) => res,
            };
            match snapshot_res {
                Ok(rows) => rows
                    .into_iter()
                    .filter(|(_, p)| could_have_been_walked(p))
                    .collect::<Vec<_>>(),
                Err(_) if shutdown.is_requested() => {
                    stats.cancelled = true;
                    break;
                }
                Err(e) => {
                    warn!(
                        workspace = %ws,
                        project = %proj,
                        error = %e,
                        "reconcile-delete: candidate snapshot failed; skipping this scope's \
                         missing-page check this pass",
                    );
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        let walk_res = tokio::select! {
            biased;
            () = shutdown.recv() => {
                stats.cancelled = true;
                break;
            }
            res = tokio::task::spawn_blocking(move || walk_markdown_partial(&proj_root)) => res,
        };
        let (pages, walk_partial) =
            walk_res.map_err(|e| WikiError::Io(std::io::Error::other(e.to_string())))??;
        let mut walked: HashSet<PagePath> = HashSet::with_capacity(pages.len());
        let mut scope_fingerprints: HashMap<PagePath, FileFingerprint> =
            HashMap::with_capacity(pages.len());
        let mut batch_upserts: Vec<(PagePath, FileFingerprint)> = Vec::new();
        let mut scope_cancelled = false;
        for (path, fingerprint) in pages {
            if shutdown.is_requested() {
                scope_cancelled = true;
                stats.cancelled = true;
                break;
            }
            // Recorded before the unchanged-file skip: a skipped page was
            // still found on disk, which the reconcile-delete check needs.
            walked.insert(path.clone());
            let key = (ws, proj, path);
            // A racily clean fingerprint is neither compared nor recorded,
            // so the file is reread every pass until its timestamps age out
            // of the window.
            let fingerprint = fingerprint.filter(|f| !f.is_racy(pass_started));
            if let Some(fingerprint) = fingerprint
                && indexed_fingerprints.get(&key) == Some(&fingerprint)
            {
                scope_fingerprints.insert(key.2.clone(), fingerprint);
                stats.skipped_unchanged += 1;
                if let Some(persisted) = persisted_fingerprints.as_deref()
                    && persisted
                        .as_ref()
                        .is_none_or(|b| b.get(&key) != Some(&fingerprint))
                {
                    batch_upserts.push((key.2, fingerprint));
                }
                if batch_upserts.len() >= INCREMENTAL_FINGERPRINT_BATCH
                    && let Some(persisted) = persisted_fingerprints.as_deref_mut()
                {
                    flush_fingerprint_upserts(
                        wiki,
                        ws,
                        proj,
                        &mut batch_upserts,
                        indexed_fingerprints,
                        persisted,
                    )
                    .await;
                }
                continue;
            }
            let path = key.2.clone();
            let reindex_res = tokio::select! {
                biased;
                () = shutdown.recv() => {
                    scope_cancelled = true;
                    stats.cancelled = true;
                    break;
                }
                res = wiki.reindex_page(ws, proj, path.clone()) => res,
            };
            match reindex_res {
                Ok(_) => {
                    stats.indexed += 1;
                    // The fingerprint was taken by the walk, before the
                    // reindex read the file, so a write racing that read
                    // leaves a stale fingerprint and the next pass rereads.
                    if let Some(fingerprint) = fingerprint {
                        scope_fingerprints.insert(key.2.clone(), fingerprint);
                        indexed_fingerprints.insert(key.clone(), fingerprint);
                        if let Some(persisted) = persisted_fingerprints.as_deref()
                            && persisted
                                .as_ref()
                                .is_none_or(|b| b.get(&key) != Some(&fingerprint))
                        {
                            batch_upserts.push((key.2, fingerprint));
                        }
                        if batch_upserts.len() >= INCREMENTAL_FINGERPRINT_BATCH
                            && let Some(persisted) = persisted_fingerprints.as_deref_mut()
                        {
                            flush_fingerprint_upserts(
                                wiki,
                                ws,
                                proj,
                                &mut batch_upserts,
                                indexed_fingerprints,
                                persisted,
                            )
                            .await;
                        }
                    }
                }
                Err(WikiError::Store(ai_memory_store::StoreError::SessionPurged(_))) => {
                    stats.skipped_purged_sessions += 1;
                }
                Err(WikiError::Store(
                    ai_memory_store::StoreError::ReaderClosed
                    | ai_memory_store::StoreError::WriterClosed,
                )) if shutdown.is_requested() => {
                    scope_cancelled = true;
                    stats.cancelled = true;
                    break;
                }
                Err(e) => warn!(path = %path, error = %e, "reconcile reindex failed"),
            }
        }

        if scope_cancelled {
            if !batch_upserts.is_empty()
                && let Some(persisted) = persisted_fingerprints.as_deref_mut()
            {
                flush_fingerprint_upserts(
                    wiki,
                    ws,
                    proj,
                    &mut batch_upserts,
                    indexed_fingerprints,
                    persisted,
                )
                .await;
            }
            break;
        }

        visited_valid_scopes.insert((ws, proj));
        indexed_fingerprints.retain(|(k_ws, k_proj, k_path), _| {
            (*k_ws, *k_proj) != (ws, proj) || scope_fingerprints.contains_key(k_path)
        });
        for (path, fp) in &scope_fingerprints {
            indexed_fingerprints.insert((ws, proj, path.clone()), *fp);
        }
        if let Some(persisted) = persisted_fingerprints.as_deref_mut() {
            persist_scope_fingerprint_changes(
                wiki,
                ws,
                proj,
                &scope_fingerprints,
                &mut batch_upserts,
                persisted,
            )
            .await;
        }

        if tombstones_enabled {
            if shutdown.is_requested() {
                stats.cancelled = true;
                break;
            }
            reconcile_missing_pages(
                wiki,
                ws,
                proj,
                &pre_walk_snapshot,
                &walked,
                walk_partial,
                missing_streaks,
                &mut stats,
            )
            .await;
        }
    }

    if !stats.cancelled {
        // A project can move away and back with the same page IDs. A miss
        // before the move must not count toward a tombstone after its return.
        missing_streaks.retain(|(ws, proj, _), _| visited_valid_scopes.contains(&(*ws, *proj)));
        indexed_fingerprints
            .retain(|(k_ws, k_proj, _), _| visited_valid_scopes.contains(&(*k_ws, *k_proj)));
        if let Some(persisted) = persisted_fingerprints {
            persist_unvisited_or_fallback_fingerprints(
                wiki,
                &visited_valid_scopes,
                indexed_fingerprints,
                persisted,
            )
            .await;
        }
    }

    if is_cold {
        tracing::info!(
            scopes = scope_count,
            indexed = stats.indexed,
            skipped_unchanged = stats.skipped_unchanged,
            skipped_orphans = stats.skipped_orphans,
            cancelled = stats.cancelled,
            elapsed_ms = pass_timer.elapsed().as_millis(),
            "cold wiki watcher reconciliation completed"
        );
    }

    // debug!, not info!: this fires every RECONCILE_INTERVAL regardless of
    // activity, so at info it is ~half the default server log (#894). Its
    // failure signals stay loud — the per-page `warn!` above, the
    // `watcher_degraded` `error!`, and the `info!` recovery transition.
    debug!(
        indexed = stats.indexed,
        skipped_orphans = stats.skipped_orphans,
        skipped_purged_sessions = stats.skipped_purged_sessions,
        tombstoned_missing = stats.tombstoned_missing,
        circuit_broken_scopes = stats.circuit_broken_scopes,
        skipped_unchanged = stats.skipped_unchanged,
        cancelled = stats.cancelled,
        "reconciliation pass complete",
    );
    Ok(stats)
}

#[derive(Default)]
pub(crate) struct ScopeDirectories {
    pub(crate) projects: Vec<(WorkspaceId, ProjectId, PathBuf)>,
    pub(crate) workspaces: Vec<(WorkspaceId, PathBuf)>,
}

/// Walk the UUID-keyed workspace and project directories under the wiki root.
pub(crate) fn walk_scope_dirs(wiki_root: &Path) -> WikiResult<ScopeDirectories> {
    let root_metadata = match std::fs::symlink_metadata(wiki_root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ScopeDirectories::default());
        }
        Err(error) => return Err(error.into()),
    };
    if crate::confinement::is_link_like(&root_metadata) {
        return Err(WikiError::Confinement {
            path: wiki_root.to_path_buf(),
            reason: "symbolic links and reparse points are not allowed in the wiki project tree",
        });
    }
    let mut out = ScopeDirectories::default();
    let ws_read = match std::fs::read_dir(wiki_root) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(WikiError::Io(e)),
    };
    for ws_entry in ws_read {
        let ws_entry = ws_entry?;
        let ws_metadata = std::fs::symlink_metadata(ws_entry.path())?;
        if crate::confinement::is_link_like(&ws_metadata) || !ws_metadata.is_dir() {
            continue;
        }
        let ws_name = ws_entry.file_name();
        let Some(ws_str) = ws_name.to_str() else {
            continue;
        };
        let Ok(ws_id) = WorkspaceId::from_str(ws_str) else {
            continue;
        };
        let proj_read = match std::fs::read_dir(ws_entry.path()) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for proj_entry in proj_read {
            let proj_entry = proj_entry?;
            let proj_metadata = std::fs::symlink_metadata(proj_entry.path())?;
            if crate::confinement::is_link_like(&proj_metadata) || !proj_metadata.is_dir() {
                continue;
            }
            let proj_name = proj_entry.file_name();
            let Some(proj_str) = proj_name.to_str() else {
                continue;
            };
            let Ok(proj_id) = ProjectId::from_str(proj_str) else {
                continue;
            };
            out.projects.push((ws_id, proj_id, proj_entry.path()));
        }
        out.workspaces.push((ws_id, ws_entry.path()));
    }
    out.projects.sort_unstable_by(|a, b| {
        (a.0.as_bytes(), a.1.as_bytes()).cmp(&(b.0.as_bytes(), b.1.as_bytes()))
    });
    out.workspaces
        .sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    Ok(out)
}

/// Parse `(WorkspaceId, ProjectId, PagePath)` from a filesystem event path.
///
/// Expects the path to have the structure:
/// `<wiki_root>/<ws_uuid>/<proj_uuid>/<page-path...>`
///
/// Returns `None` when:
/// - The path does not start with `wiki_root`.
/// - The first segment is not a valid UUID (`WorkspaceId`).
/// - The second segment is not a valid UUID (`ProjectId`).
/// - There are no remaining segments (the page path would be empty).
pub(crate) fn extract_project_ids(
    wiki_root: &Path,
    event_path: &Path,
) -> Option<(WorkspaceId, ProjectId, PagePath)> {
    let rel = event_path.strip_prefix(wiki_root).ok()?;
    let mut components = rel.components();

    let ws_seg = components.next()?.as_os_str().to_str()?;
    let ws_id = WorkspaceId::from_str(ws_seg).ok()?;

    let proj_seg = components.next()?.as_os_str().to_str()?;
    let proj_id = ProjectId::from_str(proj_seg).ok()?;

    // Rejoin remaining segments as the page path.
    let page_rel: std::path::PathBuf = components.collect();
    let page_str = crate::git::slash_path(&page_rel);
    if page_str.is_empty() {
        return None;
    }
    let page_path = PagePath::new(page_str).ok()?;
    Some((ws_id, proj_id, page_path))
}

fn extract_project_dir_ids(
    wiki_root: &Path,
    event_path: &Path,
) -> Option<(WorkspaceId, ProjectId, std::path::PathBuf)> {
    let rel = event_path.strip_prefix(wiki_root).ok()?;
    let mut components = rel.components();

    let ws_seg = components.next()?.as_os_str().to_str()?;
    let ws_id = WorkspaceId::from_str(ws_seg).ok()?;

    let proj_seg = components.next()?.as_os_str().to_str()?;
    let proj_id = ProjectId::from_str(proj_seg).ok()?;

    Some((ws_id, proj_id, wiki_root.join(ws_seg).join(proj_seg)))
}

pub(crate) fn walk_markdown(root: &Path) -> WikiResult<Vec<PagePath>> {
    walk_markdown_partial(root)
        .map(|(pages, _partial)| pages.into_iter().map(|(path, _)| path).collect())
}

/// Like [`walk_markdown`], but also reports whether any directory in the
/// tree — including `root` itself — could not be read because it no longer
/// exists.
///
/// A `true` second element means the walk is **partial**: some branch
/// vanished mid-walk (a git checkout, a bind-mount hiccup, a concurrent
/// project move) rather than every page under it having actually been
/// deleted one at a time. The reconcile-delete safety net (#929 design item
/// #3) relies on this to tell those two situations apart — treating a
/// partial walk's absent pages as deletion evidence would tombstone pages
/// that are still there, just temporarily unreadable.
///
/// Each page comes with the [`FileFingerprint`] of the metadata the walk
/// already read for it.
pub(crate) fn walk_markdown_partial(root: &Path) -> WikiResult<(Vec<WalkedPage>, bool)> {
    let mut out = Vec::new();
    let mut partial = false;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let metadata = match std::fs::symlink_metadata(&dir) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                partial = true;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if crate::confinement::is_link_like(&metadata) {
            continue;
        }
        let read = match std::fs::read_dir(&dir) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                partial = true;
                continue;
            }
            Err(e) => return Err(WikiError::Io(e)),
        };
        for entry in read {
            let entry = entry?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            let ft = metadata.file_type();
            if crate::confinement::is_link_like(&metadata) {
                continue;
            }
            if ft.is_dir() {
                if path
                    .strip_prefix(root)
                    .ok()
                    .and_then(|rel| rel.components().next())
                    .and_then(|c| c.as_os_str().to_str())
                    .is_some_and(|segment| segment == "_pending")
                {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file()
                && is_markdown(&path)
                && !is_tempfile(&path)
                && let Some(pp) = page_path_relative_to(root, &path)
                && !is_pending_path(&pp)
                && !is_reserved_page_file(&path, &pp)
            {
                out.push((pp, FileFingerprint::of(&metadata)));
            }
        }
    }
    Ok((out, partial))
}

pub(crate) fn is_pending_path(page_path: &PagePath) -> bool {
    page_path.as_str() == "_pending" || page_path.as_str().starts_with("_pending/")
}

fn is_markdown(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "md")
}

fn is_tempfile(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(".ai-memory-tmp."))
}

/// `_meta.md` is the per-scope manifest the engine writes (workspace/project
/// name, repo path, and optional repository identity coordinates) so the wiki
/// tree is self-describing. It describes the
/// scope, it is never a wiki page.
pub(crate) fn is_manifest_filename(page_path: &PagePath) -> bool {
    // Match the writer's rule exactly (`refuse_scope_manifest`): an exact
    // `_meta.md` basename is refused at any depth (the indexer never reads a
    // nested one either), while a case variant is refused only at the
    // project root, where APFS/NTFS resolve `_META.md` to the manifest
    // (#462). A nested `notes/_Meta.md` stays an ordinary page.
    page_path
        .as_str()
        .rsplit('/')
        .next()
        .is_some_and(|name| name == "_meta.md")
        || crate::wiki::aliases_scope_manifest(page_path)
}

/// Returns `true` for markdown files that are NOT wiki pages and must be
/// skipped by the indexer:
/// - `_meta.md` (the self-describing scope manifest) and `bootstrap.md` —
///   always; and
/// - the raw event ledger (`log.md` / exact `log-YYYY-MM.md`) — skipping which
///   avoids supersession loops, since every `append_event` write triggers a
///   watcher event. A reserved-looking filename is skipped only when its
///   first body line is a raw hook log entry; ordinary markdown pages with
///   those names are indexed, frontmatter or not.
fn is_reserved_page_file(abs: &Path, page_path: &PagePath) -> bool {
    if is_manifest_filename(page_path) || page_path.as_str() == "bootstrap.md" {
        return true;
    }
    crate::ledger::is_log_ledger_filename(page_path) && crate::ledger::opens_with_log_ledger(abs)
}

fn page_path_relative_to(root: &Path, abs: &Path) -> Option<PagePath> {
    let rel: &Path = abs.strip_prefix(root).ok()?;
    PagePath::new(crate::git::slash_path(rel)).ok()
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use ai_memory_store::Store;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[cfg(windows)]
    fn create_test_symlink_file(target: &Path, link: &Path) -> bool {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(1314) => {
                eprintln!("skipping symlink assertion: Windows symlink privilege unavailable");
                false
            }
            Err(e) => panic!("failed to create symlink {}: {e}", link.display()),
        }
    }

    #[cfg(unix)]
    fn create_test_symlink_file(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }

    #[cfg(windows)]
    fn create_test_symlink_dir(target: &Path, link: &Path) -> bool {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(1314) => {
                eprintln!("skipping directory reparse assertion: Windows privilege unavailable");
                false
            }
            Err(e) => panic!("failed to create directory link {}: {e}", link.display()),
        }
    }

    #[cfg(unix)]
    fn create_test_symlink_dir(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }

    async fn setup() -> (TempDir, Store, Wiki, WorkspaceId, ProjectId) {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store
            .writer
            .get_or_create_workspace("default")
            .await
            .unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "scratch", None)
            .await
            .unwrap();
        // Every production wiki the watcher actually clones carries a store
        // reader (`serve.rs` attaches one before the embedder or the
        // watcher) — attached here too so tests exercise the same
        // reader-dependent path `reindex_page` uses to decide whether a
        // reindexed page is eligible for embedding (#929), not the fail-closed
        // no-reader fallback.
        let wiki = Wiki::new(tmp.path(), store.writer.clone())
            .unwrap()
            .with_store_reader(store.reader.clone());
        (tmp, store, wiki, ws, proj)
    }

    /// A purge whose page-file cleanup failed must not be undone by the next
    /// tick (#701).
    ///
    /// The guard #696 added closes the window where a reindex interleaves
    /// between the database delete and the file cleanup. It cannot cover the
    /// case where the file *outlives* the purge: a cleanup failure is a
    /// reported, already-tested outcome, and after one the rows are gone while
    /// the markdown is still on disk. Reverting the tombstone gate fails this.
    #[tokio::test]
    async fn manual_survivor_remains_reindexable_after_session_purge() {
        let (_tmp, store, wiki, ws, proj) = setup().await;
        let sid = ai_memory_core::SessionId::new();
        store
            .writer
            .begin_session(ai_memory_core::NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: ai_memory_core::AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        let path = PagePath::new(format!("sessions/{sid}.md")).unwrap();
        let abs = wiki.abs_path(ws, proj, &path);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(
            &abs,
            format!("---\ntitle: Session\nsession_id: {sid}\n---\n\noriginalsummarytoken\n"),
        )
        .unwrap();
        let id = wiki.reindex_page(ws, proj, path.clone()).await.unwrap();
        store.writer.end_session(sid, Some(id)).await.unwrap();
        // A manual replacement has no session_id; the store deliberately preserves it (#866).
        std::fs::write(&abs, "---\ntitle: Manual\n---\n\nmanualbeforetoken\n").unwrap();
        wiki.reindex_page(ws, proj, path.clone()).await.unwrap();
        let outcome = wiki
            .purge_session(ws, proj, sid, None, ai_memory_store::Compaction::Skip)
            .await
            .unwrap();
        assert_eq!(outcome.summary.pages_deleted, 1);
        assert!(outcome.summary.removed_paths.is_empty());
        assert!(abs.is_file());
        assert_eq!(
            store
                .reader
                .search_pages("manualbeforetoken".into(), 10, None)
                .await
                .unwrap()
                .len(),
            1
        );
        for (indexer, token) in [
            ("reconcile", "manualreconciletoken"),
            ("file event", "manualfileeventtoken"),
            ("directory event", "manualdirectorytoken"),
            ("rebuild", "manualrebuildtoken"),
        ] {
            std::fs::write(&abs, format!("---\ntitle: Manual\n---\n\n{token}\n")).unwrap();
            match indexer {
                "reconcile" => {
                    let stats = reconcile(
                        &wiki,
                        &mut MissingStreaks::new(),
                        &mut IndexedFingerprints::new(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(stats.skipped_purged_sessions, 0);
                }
                "file event" => {
                    handle_event(
                        &wiki,
                        EventKind::Modify(notify::event::ModifyKind::Any),
                        &abs,
                    )
                    .await;
                }
                "directory event" => {
                    assert!(
                        reindex_project_dir(&wiki, ws, proj, wiki.project_root(ws, proj)).await
                    );
                }
                "rebuild" => {
                    let summary = wiki.reindex_all().await.unwrap();
                    assert_eq!(summary.skipped_purged_sessions, 0);
                }
                _ => unreachable!(),
            }
            let hits = store
                .reader
                .search_pages(token.into(), 10, None)
                .await
                .unwrap();
            assert_eq!(
                hits.len(),
                1,
                "{indexer} must keep the preserved manual page editable"
            );
        }
    }

    #[tokio::test]
    async fn purged_session_page_is_not_resurrected_by_a_reconcile_tick() {
        let (tmp, store, wiki, ws, proj) = setup().await;
        let sid = ai_memory_core::SessionId::new();
        store
            .writer
            .begin_session(ai_memory_core::NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj,
                agent_kind: ai_memory_core::AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();

        let sessions_dir = tmp
            .path()
            .join("wiki")
            .join(ws.to_string())
            .join(proj.to_string())
            .join("sessions");
        std::fs::create_dir_all(&sessions_dir).unwrap();
        let abs = sessions_dir.join(format!("{sid}.md"));
        std::fs::write(&abs, "---\ntitle: Session\n---\n\nzimbabwe pineapple\n").unwrap();
        let path = PagePath::new(format!("sessions/{sid}.md")).unwrap();
        let page_id = wiki.reindex_page(ws, proj, path.clone()).await.unwrap();
        store.writer.end_session(sid, Some(page_id)).await.unwrap();
        assert_eq!(
            store
                .reader
                .search_pages("zimbabwe".into(), 10, None)
                .await
                .unwrap()
                .len(),
            1,
            "precondition: the session page is indexed",
        );

        // Make the unlink fail the way a read-only mount or a sharing
        // violation does — the markdown itself stays intact and readable.
        #[cfg(unix)]
        let original = std::fs::metadata(&sessions_dir).unwrap().permissions();
        #[cfg(unix)]
        {
            let mut locked = original.clone();
            locked.set_readonly(true);
            std::fs::set_permissions(&sessions_dir, locked).unwrap();
        }
        #[cfg(windows)]
        let _file_lock = {
            use std::os::windows::fs::OpenOptionsExt;

            // Windows checks the file handle's share mode when unlinking;
            // a readonly directory does not prevent deletion there.
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0x0000_0001 | 0x0000_0002) // FILE_SHARE_READ | FILE_SHARE_WRITE
                .open(&abs)
                .unwrap()
        };
        let outcome = wiki
            .purge_session(ws, proj, sid, None, ai_memory_store::Compaction::Skip)
            .await
            .unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&sessions_dir, original).unwrap();

        // Preconditions: this is the reported `files_failed` state.
        assert_eq!(
            outcome.files_failed,
            vec![path.clone()],
            "precondition: the unlink must have failed",
        );
        assert!(abs.exists(), "precondition: the page file survived");
        assert!(
            store
                .reader
                .search_pages("zimbabwe".into(), 10, None)
                .await
                .unwrap()
                .is_empty(),
            "precondition: the purge made the page unsearchable",
        );

        let stats = reconcile(
            &wiki,
            &mut MissingStreaks::new(),
            &mut IndexedFingerprints::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            stats.skipped_orphans, 0,
            "a session purge leaves the project row, so the orphan guard passes",
        );
        assert_eq!(
            stats.skipped_purged_sessions, 1,
            "the leftover page is skipped, and the pass says so",
        );

        let back = store
            .reader
            .search_pages("zimbabwe".into(), 10, None)
            .await
            .unwrap();
        assert!(
            back.is_empty(),
            "a purged session's page must not be resurrected from a leftover file: {back:?}",
        );
    }

    /// `extract_project_ids` must parse a valid `<ws>/<proj>/<path>` triplet.
    #[test]
    fn extract_project_ids_valid_path() {
        let wiki_root = Path::new("/data/wiki");
        let ws_id = WorkspaceId::new();
        let proj_id = ProjectId::new();
        let event_path =
            std::path::PathBuf::from(format!("/data/wiki/{}/{}/decisions/foo.md", ws_id, proj_id));
        let result = extract_project_ids(wiki_root, &event_path);
        assert!(
            result.is_some(),
            "must extract IDs from valid namespaced path"
        );
        let (ws, proj, pp) = result.unwrap();
        assert_eq!(ws, ws_id);
        assert_eq!(proj, proj_id);
        assert_eq!(pp.as_str(), "decisions/foo.md");
    }

    /// `extract_project_ids` must return `None` when the first segment is not a UUID.
    #[test]
    fn extract_project_ids_garbage_first_segment() {
        let wiki_root = Path::new("/data/wiki");
        let event_path = Path::new("/data/wiki/not-a-uuid/some-proj/foo.md");
        assert!(
            extract_project_ids(wiki_root, event_path).is_none(),
            "garbage first segment must return None"
        );
    }

    /// `extract_project_ids` must return `None` for flat (non-namespaced) paths.
    #[test]
    fn extract_project_ids_flat_path_returns_none() {
        let wiki_root = Path::new("/data/wiki");
        let event_path = Path::new("/data/wiki/foo.md");
        assert!(
            extract_project_ids(wiki_root, event_path).is_none(),
            "flat path with no namespace must return None"
        );
    }

    /// `extract_project_ids` must return `None` when the second segment is not a valid UUID.
    #[test]
    fn extract_rejects_garbage_in_project_segment() {
        let wiki_root = Path::new("/tmp/wiki");
        let ws = WorkspaceId::new().to_string();
        let event_path =
            std::path::PathBuf::from(format!("/tmp/wiki/{ws}/not-a-uuid/decisions/foo.md"));
        assert!(
            extract_project_ids(wiki_root, &event_path).is_none(),
            "garbage project segment must return None"
        );
    }

    /// `extract_project_ids` must return `None` when there is no page path
    /// after the two UUID segments (would produce an empty `PagePath`).
    #[test]
    fn extract_rejects_empty_page_path() {
        let wiki_root = Path::new("/tmp/wiki");
        let ws = WorkspaceId::new().to_string();
        let proj = ProjectId::new().to_string();
        // Just the project dir itself with no page path beneath.
        let event_path = std::path::PathBuf::from(format!("/tmp/wiki/{ws}/{proj}"));
        assert!(
            extract_project_ids(wiki_root, &event_path).is_none(),
            "missing page path must return None"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn picks_up_externally_created_file() {
        let (tmp, store, wiki, ws, proj) = setup().await;

        // Create the project directory BEFORE starting the watcher so
        // the inotify backend adds a watch for it immediately. If we
        // created it after, there is a race between the new-dir event
        // and the file-write event that can cause the watcher to miss
        // the file on slower Linux inotify instances.
        let proj_dir = tmp
            .path()
            .join("wiki")
            .join(ws.to_string())
            .join(proj.to_string());
        std::fs::create_dir_all(&proj_dir).unwrap();

        let handle = WatcherHandle::start(wiki.clone()).unwrap();
        // FSEvents can report readiness before the recursive watch is fully
        // settled. Give the backend one debounce window before creating the
        // file so this test checks event delivery, not watcher-start races.
        tokio::time::sleep(DEBOUNCE_WINDOW + Duration::from_millis(200)).await;

        // Drop a file inside the per-project directory, bypassing the wiki write API
        // (simulating an external editor).
        let target = proj_dir.join("external.md");
        std::fs::write(&target, "Hello from outside the wiki API.\n").unwrap();

        // Poll for the row to land. Watcher debounces at 300ms; extra
        // margin for slow CI environments.
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut hits = Vec::new();
        while std::time::Instant::now() < deadline {
            hits = store
                .reader
                .search_pages("outside".into(), 5, None)
                .await
                .unwrap();
            if !hits.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!hits.is_empty(), "watcher did not pick up external write");
        assert_eq!(hits[0].path.as_str(), "external.md");
        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn generic_modify_only_skips_the_parent_directory_on_windows() {
        let (tmp, store, wiki, ws, proj) = setup().await;
        let dir = proj_dir(&tmp, ws, proj).join("notes");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("external.md");
        std::fs::write(&file, "Reindex this page.\n").unwrap();
        let modified = EventKind::Modify(notify::event::ModifyKind::Any);

        // FSEvents can report only the directory. Windows reports the file
        // separately and must not walk the project for its parent's timestamp.
        handle_event(&wiki, modified, &dir).await;
        let indexed = || {
            store
                .reader
                .latest_page_id_by_ids(ws, proj, "notes/external.md".into())
        };
        assert_eq!(indexed().await.unwrap().is_none(), cfg!(windows));

        handle_event(&wiki, modified, &file).await;
        assert!(indexed().await.unwrap().is_some());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn directory_arrival_survives_a_following_windows_modify() {
        use notify::event::{CreateKind, ModifyKind, RenameMode};

        let (tmp, store, wiki, ws, proj) = setup().await;
        let now = tokio::time::Instant::now();
        for (name, arrival) in [
            ("created", EventKind::Create(CreateKind::Folder)),
            ("untyped", EventKind::Create(CreateKind::Any)),
            (
                "renamed",
                EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            ),
        ] {
            // A moved tree need not generate events for its existing files.
            let dir = proj_dir(&tmp, ws, proj).join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("old.md"), "Already here.\n").unwrap();
            let mut pending = PendingDebounce::new();
            pending.record(dir.clone(), arrival, now);
            pending.record(dir, EventKind::Modify(ModifyKind::Any), now);
            let ready = pending.drain_ready(now + DEBOUNCE_WINDOW);
            handle_ready_events(&wiki, ready, &mut ShutdownSignal::never()).await;
            let page = store
                .reader
                .latest_page_id_by_ids(ws, proj, format!("{name}/old.md"))
                .await
                .unwrap();
            assert!(page.is_some(), "lost {arrival:?} during debounce");
        }
    }

    #[tokio::test]
    async fn directory_events_scan_each_project_once_per_flush() {
        let (log, _guard, _companion) = crate::markdown::log_capture::capture_warns();
        let (tmp, store, wiki, ws, proj) = setup().await;
        let other = store
            .writer
            .get_or_create_project(ws, "other", None)
            .await
            .unwrap();
        let mut ready = Vec::new();
        for (id, name) in [(proj, "first.md"), (other, "second.md")] {
            let root = proj_dir(&tmp, ws, id);
            let nested = root.join("notes");
            std::fs::create_dir_all(&nested).unwrap();
            // Each parse emits a warning even if the store skips the unchanged page.
            std::fs::write(
                root.join(name),
                "---\nrelations:\n  fixes: [\"notes/draft.txt\"]\n---\n\nbody\n",
            )
            .unwrap();
            ready.push((root, EventKind::Create(notify::event::CreateKind::Folder)));
            ready.push((nested, EventKind::Create(notify::event::CreateKind::Folder)));
        }

        for flush in 1..=2 {
            handle_ready_events(&wiki, ready.clone(), &mut ShutdownSignal::never()).await;
            for name in ["first.md", "second.md"] {
                let parses = log
                    .text()
                    .lines()
                    .filter(|line| {
                        line.contains("relation target is not a page") && line.contains(name)
                    })
                    .count();
                assert_eq!(parses, flush, "{name} after flush {flush}");
            }
        }
    }

    /// The watcher reports what the next auto-commit must stage: removals,
    /// and files the indexer skips; never the wiki's own git directory.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn events_report_their_paths_for_the_next_commit() {
        let (_tmp, _store, wiki, ws, proj) = setup().await;
        let proj_dir = wiki.root().join(ws.to_string()).join(proj.to_string());
        std::fs::create_dir_all(&proj_dir).unwrap();
        let ledger = proj_dir.join("events.jsonl");
        std::fs::write(&ledger, "{}\n").unwrap();
        let git_log = wiki.root().join(".git/logs/HEAD");
        std::fs::create_dir_all(git_log.parent().unwrap()).unwrap();
        std::fs::write(&git_log, "ref\n").unwrap();
        let nested_git = proj_dir.join(".git/config");
        std::fs::create_dir_all(nested_git.parent().unwrap()).unwrap();
        std::fs::write(&nested_git, "config\n").unwrap();
        let gone = proj_dir.join("gone.md");

        for (kind, path) in [
            (EventKind::Create(notify::event::CreateKind::File), &ledger),
            (EventKind::Modify(notify::event::ModifyKind::Any), &git_log),
            (
                EventKind::Create(notify::event::CreateKind::File),
                &nested_git,
            ),
            (EventKind::Remove(notify::event::RemoveKind::File), &gone),
            (EventKind::Remove(notify::event::RemoveKind::File), &git_log),
            (
                EventKind::Remove(notify::event::RemoveKind::File),
                &nested_git,
            ),
        ] {
            handle_event(&wiki, kind, path).await;
        }

        let reported = wiki.git().written_paths();
        let rel = |p: &Path| p.strip_prefix(wiki.root()).unwrap().to_path_buf();
        assert!(reported.contains(&rel(&ledger)), "{reported:?}");
        assert!(reported.contains(&rel(&gone)), "{reported:?}");
        assert!(
            !reported
                .iter()
                .any(|p| p.components().any(|c| c.as_os_str() == ".git")),
            "{reported:?}"
        );
    }

    /// A page renamed away with an external tool arrives as
    /// `Modify(Name(RenameMode::From))`, never as a `Remove`; the next
    /// commit must still drop it from the tree.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_renamed_away_page_is_reported_and_dropped_from_the_tree() {
        let (_tmp, _store, wiki, ws, proj) = setup().await;
        let proj_dir = wiki.root().join(ws.to_string()).join(proj.to_string());
        let notes = proj_dir.join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        let gone = notes.join("a.md");
        let kept = notes.join("b.md");
        std::fs::write(&gone, "renamed away\n").unwrap();
        std::fs::write(&kept, "still here\n").unwrap();
        let rel = |p: &Path| p.strip_prefix(wiki.root()).unwrap().to_path_buf();
        wiki.git().mark_written(&gone);
        wiki.git().mark_written(&kept);
        wiki.commit_all("seed").unwrap().expect("seed commit");
        // Control: the page is in the tree before the rename.
        wiki.git().file_at_rev("HEAD", &rel(&gone)).unwrap();

        // `mv notes/a.md /tmp/`: the path is gone before the event arrives.
        std::fs::remove_file(&gone).unwrap();
        handle_event(
            &wiki,
            EventKind::Modify(notify::event::ModifyKind::Name(
                notify::event::RenameMode::From,
            )),
            &gone,
        )
        .await;

        let reported = wiki.git().written_paths();
        assert!(reported.contains(&rel(&gone)), "{reported:?}");
        wiki.commit_all("after the rename")
            .unwrap()
            .expect("a commit that drops the page");
        assert!(wiki.git().file_at_rev("HEAD", &rel(&gone)).is_err());
        // Control: the commit dropped only the page that vanished.
        assert_eq!(
            wiki.git().file_at_rev("HEAD", &rel(&kept)).unwrap(),
            b"still here\n"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reconcile_picks_up_file_added_while_watcher_offline() {
        let (tmp, store, wiki, ws, proj) = setup().await;

        // Write a file BEFORE starting the watcher — directly in the project dir.
        let proj_dir = tmp
            .path()
            .join("wiki")
            .join(ws.to_string())
            .join(proj.to_string());
        std::fs::create_dir_all(&proj_dir).unwrap();
        let target = proj_dir.join("preexisting.md");
        std::fs::write(&target, "I existed first.\n").unwrap();

        let handle = WatcherHandle::start(wiki.clone()).unwrap();
        // Hit reconcile manually instead of waiting 300s.
        reconcile(
            &wiki,
            &mut MissingStreaks::new(),
            &mut IndexedFingerprints::new(),
        )
        .await
        .unwrap();

        let hits = store
            .reader
            .search_pages("existed".into(), 5, None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path.as_str(), "preexisting.md");
        handle.shutdown().await;
    }

    /// #1975: an idle reconcile tick must not reindex a page whose file has
    /// not changed since the pass that indexed it. Reindexing every page
    /// every 30s cost a 43k-page wiki 10-20s of store round trips per tick.
    /// A rewritten file is still picked up on the next pass.
    #[tokio::test]
    async fn reconcile_skips_files_unchanged_since_they_were_indexed() {
        let (tmp, store, wiki, ws, proj) = setup().await;
        let dir = proj_dir(&tmp, ws, proj);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stable.md"), "firstversiontoken\n").unwrap();

        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();
        // Passes run well after the writes, so no timestamp is racily clean.
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        let first = reconcile_at(&wiki, &mut streaks, &mut fingerprints, later)
            .await
            .unwrap();
        assert_eq!((first.indexed, first.skipped_unchanged), (1, 0));

        let idle = reconcile_at(&wiki, &mut streaks, &mut fingerprints, later)
            .await
            .unwrap();
        assert_eq!(
            (idle.indexed, idle.skipped_unchanged),
            (0, 1),
            "an unchanged file must not be reindexed on an idle tick",
        );

        std::fs::write(dir.join("stable.md"), "secondversiontoken, longer\n").unwrap();
        let changed = reconcile_at(&wiki, &mut streaks, &mut fingerprints, later)
            .await
            .unwrap();
        assert_eq!((changed.indexed, changed.skipped_unchanged), (1, 0));
        let hits = store
            .reader
            .search_pages("secondversiontoken".into(), 5, None)
            .await
            .unwrap();
        assert_eq!(
            hits.len(),
            1,
            "a rewritten file is reindexed on the next pass"
        );

        std::fs::remove_file(dir.join("stable.md")).unwrap();
        reconcile_at(&wiki, &mut streaks, &mut fingerprints, later)
            .await
            .unwrap();
        assert!(
            fingerprints.is_empty(),
            "a file that is gone leaves the fingerprint map",
        );
    }

    /// The #1975 skip is what stops a page with an invalid `relations:` target
    /// from logging on every tick, and only the pass that indexes the file
    /// logs: once per process for a stable file, and again after an edit.
    #[tokio::test]
    async fn reconcile_warns_about_an_invalid_relation_only_when_it_indexes_the_page() {
        let (log, _guard, _companion) = crate::markdown::log_capture::capture_warns();
        let (tmp, _store, wiki, ws, proj) = setup().await;
        let dir = proj_dir(&tmp, ws, proj);
        std::fs::create_dir_all(&dir).unwrap();
        let page = dir.join("carrier.md");
        std::fs::write(
            &page,
            "---\ntitle: Carrier\nrelations:\n  fixes: [\"notes/draft.txt\"]\n---\n\nfirst\n",
        )
        .unwrap();
        let warnings = || {
            log.text()
                .lines()
                .filter(|line| {
                    line.contains("relation target is not a page") && line.contains("carrier.md")
                })
                .count()
        };

        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        reconcile_at(&wiki, &mut streaks, &mut fingerprints, later)
            .await
            .unwrap();
        assert_eq!(warnings(), 1, "the indexing pass names the page once");

        for _ in 0..3 {
            reconcile_at(&wiki, &mut streaks, &mut fingerprints, later)
                .await
                .unwrap();
        }
        assert_eq!(warnings(), 1, "idle passes must stay silent");

        std::fs::write(
            &page,
            "---\ntitle: Carrier\nrelations:\n  fixes: [\"notes/draft.txt\"]\n---\n\nsecond, longer\n",
        )
        .unwrap();
        reconcile_at(&wiki, &mut streaks, &mut fingerprints, later)
            .await
            .unwrap();
        assert_eq!(warnings(), 2, "an edited page is reported again");
    }

    /// Git's racily-clean rule for the #1975 skip: a fingerprint whose mtime
    /// is not yet older than [`RACY_FINGERPRINT_WINDOW`] at the start of the
    /// pass cannot prove the file unchanged, because a same-length edit
    /// landing after the reindex read but in the same timestamp tick would
    /// look identical. Such a file is reread on every pass until it ages out.
    #[tokio::test]
    async fn reconcile_rereads_a_racily_clean_file_until_its_mtime_ages_out() {
        let (tmp, _store, wiki, ws, proj) = setup().await;
        let dir = proj_dir(&tmp, ws, proj);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("fresh.md");
        std::fs::write(&file, "racytoken\n").unwrap();
        // The pass starts at the file's own mtime: the worst case, and
        // independent of how long the test machine takes to get here.
        let written = std::fs::metadata(&file).unwrap().modified().unwrap();

        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();
        for pass in 0..2 {
            let stats = reconcile_at(&wiki, &mut streaks, &mut fingerprints, written)
                .await
                .unwrap();
            assert_eq!(
                (stats.indexed, stats.skipped_unchanged),
                (1, 0),
                "pass {pass}: a racily clean file must be reread",
            );
        }
        assert!(
            fingerprints.is_empty(),
            "a racily clean fingerprint is never recorded",
        );

        let aged = written + RACY_FINGERPRINT_WINDOW + Duration::from_secs(1);
        let first_trusted = reconcile_at(&wiki, &mut streaks, &mut fingerprints, aged)
            .await
            .unwrap();
        assert_eq!(
            (first_trusted.indexed, first_trusted.skipped_unchanged),
            (1, 0)
        );
        let idle = reconcile_at(&wiki, &mut streaks, &mut fingerprints, aged)
            .await
            .unwrap();
        assert_eq!(
            (idle.indexed, idle.skipped_unchanged),
            (0, 1),
            "once its timestamps are older than the window the file is skipped",
        );
    }

    #[test]
    fn racy_fingerprint_window_brackets_the_pass_start() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f.md");
        std::fs::write(&file, "x").unwrap();
        let fingerprint = FileFingerprint::of(&std::fs::metadata(&file).unwrap()).unwrap();
        let mtime = fingerprint.modified;
        assert!(fingerprint.is_racy(mtime), "mtime equal to the pass start");
        assert!(
            fingerprint.is_racy(mtime - Duration::from_secs(1)),
            "mtime after the pass start (clock skew or a backwards step)",
        );
        assert!(fingerprint.is_racy(mtime + RACY_FINGERPRINT_WINDOW - Duration::from_millis(1)));
        // Unix also checks the change time; give it the same slack, since the
        // write above sets both to about the same instant.
        assert!(!fingerprint.is_racy(mtime + RACY_FINGERPRINT_WINDOW + Duration::from_secs(1)));
    }

    /// The unchanged-file skip must still count a skipped page as found on
    /// disk. Otherwise the reconcile-delete safety net reads every stable
    /// page as missing and attempts a tombstone after two idle passes, which
    /// only the file-exists recheck inside the tombstone then refuses (#1975).
    #[tokio::test]
    async fn reconcile_delete_never_tombstones_a_page_skipped_as_unchanged() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let stable = PagePath::new("stable.md").unwrap();
        let id = write_and_index(&wiki, &tmp, ws, proj, stable.as_str(), "stays put").await;
        let churn = proj_dir(&tmp, ws, proj).join("churn.md");

        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        for pass in 0..4 {
            // A page that changes every pass keeps the walk non-empty, so
            // the empty-walk breaker cannot hide a wrongly "missing" page.
            std::fs::write(&churn, "x".repeat(pass + 1)).unwrap();
            let stats = reconcile_at(&wiki, &mut streaks, &mut fingerprints, later)
                .await
                .unwrap();
            assert_eq!(stats.tombstoned_missing, 0, "pass {pass}");
            assert!(
                streaks.is_empty(),
                "pass {pass}: a skipped page must not start a missing streak: {streaks:?}",
            );
        }
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, stable.as_str().to_string())
                .await
                .unwrap(),
            Some(id),
        );
    }

    /// #613: a project directory the store has no row for must be skipped
    /// wholesale, not retried page-by-page on every pass. Regression: the OKF
    /// migration seeded `index.md` into orphan directories, and the watcher
    /// then logged a scope-resolution failure for each such file every 30s,
    /// forever, burying real warnings.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reconcile_skips_project_dirs_with_no_store_row() {
        let (tmp, store, wiki, ws, proj) = setup().await;
        let wiki_root = tmp.path().join("wiki");

        // A resolvable project (row created by setup) with a real page.
        let valid_dir = wiki_root.join(ws.to_string()).join(proj.to_string());
        std::fs::create_dir_all(&valid_dir).unwrap();
        std::fs::write(valid_dir.join("kept.md"), "validtoken content\n").unwrap();

        // An orphan directory: a well-formed UUID pair the store knows nothing
        // about, shaped like a migration-seeded shell (an `index.md` plus a
        // stale page). Nothing should index it, and it must not warn per page.
        let orphan = ProjectId::new();
        let orphan_dir = wiki_root.join(ws.to_string()).join(orphan.to_string());
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("index.md"), "seeded shell\n").unwrap();
        std::fs::write(orphan_dir.join("stale.md"), "orphantoken content\n").unwrap();

        let stats = reconcile(
            &wiki,
            &mut MissingStreaks::new(),
            &mut IndexedFingerprints::new(),
        )
        .await
        .unwrap();

        assert_eq!(
            stats.skipped_orphans, 1,
            "the rowless directory must be skipped as an orphan"
        );
        assert!(
            stats.indexed >= 1,
            "the resolvable project's page must still index, got {}",
            stats.indexed
        );

        let kept = store
            .reader
            .search_pages("validtoken".into(), 5, None)
            .await
            .unwrap();
        assert_eq!(kept.len(), 1, "the valid project's page must be indexed");

        let stranded = store
            .reader
            .search_pages("orphantoken".into(), 5, None)
            .await
            .unwrap();
        assert!(
            stranded.is_empty(),
            "an orphan directory's page must not be indexed"
        );
    }

    /// The sibling of `reconcile_skips_project_dirs_with_no_store_row` (#613):
    /// a directory event reaches the indexer through `reindex_project_dir`,
    /// which had no orphan guard. Rarer than the 30s pass, same defect.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn directory_events_skip_project_dirs_with_no_store_row() {
        let (tmp, store, wiki, ws, _proj) = setup().await;
        let wiki_root = tmp.path().join("wiki");

        let orphan = ProjectId::new();
        let orphan_dir = wiki_root.join(ws.to_string()).join(orphan.to_string());
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("index.md"), "seeded shell\n").unwrap();
        std::fs::write(orphan_dir.join("stale.md"), "eventtoken content\n").unwrap();

        // Exactly what a Create/Modify event on the directory triggers.
        let indexed = reindex_project_dir(&wiki, ws, orphan, orphan_dir).await;
        assert!(
            !indexed,
            "a rowless directory must be skipped before the walk, not walked \
             and failed page by page"
        );

        let stranded = store
            .reader
            .search_pages("eventtoken".into(), 5, None)
            .await
            .unwrap();
        assert!(
            stranded.is_empty(),
            "a rowless directory must not index through a directory event, got {}",
            stranded.len()
        );
    }

    /// The directory-event orphan guard (#616 added it beside `reconcile`'s)
    /// is the watcher's second caller that runs BEFORE `reindex_page` takes
    /// the mutation lock, so it must stay rows-only for the same reason: a
    /// `_meta.md` written from an unguarded path could land in a directory a
    /// concurrent project move is renaming away. Pages found in the walk are
    /// a different matter — `reindex_page` writes the manifest under the
    /// guard, which is safe.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn directory_events_do_not_write_scope_manifests() {
        let tmp = TempDir::new().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let ws = store.writer.get_or_create_workspace("acme").await.unwrap();
        let proj = store
            .writer
            .get_or_create_project(ws, "webapp", None)
            .await
            .unwrap();
        // The reader is what lets a manifest be written at all; without it
        // attached this would pass for the wrong reason.
        let wiki = Wiki::new(tmp.path(), store.writer.clone())
            .unwrap()
            .with_store_reader(store.reader.clone());

        let ws_dir = tmp.path().join("wiki").join(ws.to_string());
        let proj_dir = ws_dir.join(proj.to_string());
        std::fs::create_dir_all(&proj_dir).unwrap();

        assert!(
            reindex_project_dir(&wiki, ws, proj, proj_dir.clone()).await,
            "a scope the store knows is not an orphan"
        );

        assert!(
            !ws_dir.join("_meta.md").exists(),
            "the unguarded directory-event pre-check must not write files"
        );
        assert!(!proj_dir.join("_meta.md").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ignores_own_atomic_tempfiles() {
        // Quick unit test: tempfile prefix detection.
        let p = Path::new("/some/dir/.ai-memory-tmp.abc.md");
        assert!(is_tempfile(p));
        let q = Path::new("/some/dir/normal.md");
        assert!(!is_tempfile(q));
    }

    /// `walk_markdown` must not return `log.md` or `bootstrap.md`
    /// (reserved per-project files that must not become wiki pages).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn walk_markdown_skips_reserved_filenames() {
        let (tmp, store, wiki, ws, proj) = setup().await;

        let proj_dir = tmp
            .path()
            .join("wiki")
            .join(ws.to_string())
            .join(proj.to_string());
        std::fs::create_dir_all(&proj_dir).unwrap();

        // Write a legitimate page plus the reserved files (legacy
        // `log.md`, the rotated `log-YYYY-MM.md`, and `bootstrap.md`).
        // Single-word unique tokens so FTS5 (which parses hyphens as
        // operators) can match them.
        std::fs::write(proj_dir.join("real.md"), "real content\n").unwrap();
        std::fs::write(
            proj_dir.join("log.md"),
            "## [2026-06-08T12:34:56Z] session-start | logtoken unique\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("log-2026-05.md"),
            "## [2026-05-01T00:00:00Z] user-prompt | rotatedlogtoken unique\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("log-summary.md"),
            "ordinary markdown summaries regularlogtoken unique\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("bootstrap.md"),
            "bootstrapmanifest boottoken unique\n",
        )
        .unwrap();

        let handle = WatcherHandle::start(wiki.clone()).unwrap();
        // Trigger the reconciliation pass directly.
        reconcile(
            &wiki,
            &mut MissingStreaks::new(),
            &mut IndexedFingerprints::new(),
        )
        .await
        .unwrap();

        // Only `real.md` should land in the index.
        let hits = store
            .reader
            .search_pages("real content".into(), 5, None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "only the real page should be indexed");
        assert_eq!(hits[0].path.as_str(), "real.md");

        // Neither reserved file should be searchable.
        let log_hits = store
            .reader
            .search_pages("logtoken".into(), 5, None)
            .await
            .unwrap();
        assert!(log_hits.is_empty(), "log.md must not be indexed");

        let rotated_hits = store
            .reader
            .search_pages("rotatedlogtoken".into(), 5, None)
            .await
            .unwrap();
        assert!(
            rotated_hits.is_empty(),
            "log-YYYY-MM.md (rotated) must not be indexed"
        );

        let regular_hits = store
            .reader
            .search_pages("regularlogtoken".into(), 5, None)
            .await
            .unwrap();
        assert_eq!(
            regular_hits.len(),
            1,
            "ordinary log-looking markdown must still be indexed"
        );
        assert_eq!(regular_hits[0].path.as_str(), "log-summary.md");

        let boot_hits = store
            .reader
            .search_pages("boottoken".into(), 5, None)
            .await
            .unwrap();
        assert!(boot_hits.is_empty(), "bootstrap.md must not be indexed");

        handle.shutdown().await;
        drop(store);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn walk_markdown_skips_pending_auto_improve_sidecars() {
        let tmp = TempDir::new().unwrap();
        let proj_root = tmp.path().join("proj");
        std::fs::create_dir_all(proj_root.join("_pending/auto-improve")).unwrap();
        std::fs::write(proj_root.join("real.md"), "real content\n").unwrap();
        std::fs::write(
            proj_root.join("_pending/auto-improve/proposal.md"),
            "pending sidecar token\n",
        )
        .unwrap();

        let found = walk_markdown(&proj_root).unwrap();
        let names: Vec<_> = found.iter().map(|p| p.as_str().to_string()).collect();
        assert_eq!(names, vec!["real.md".to_string()]);
    }

    /// A page that *collides* with a reserved ledger name (`log.md`) but
    /// carries YAML frontmatter is a real page and MUST be indexed — not
    /// silently dropped. Regression for a prod data anomaly (a page lived at
    /// `log.md`) that a filename-only skip would lose on every reindex. The
    /// `_meta.md` manifest, by contrast, must NEVER be indexed even though it
    /// also has frontmatter.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reindex_page_by_content_not_filename() {
        let (tmp, store, wiki, ws, proj) = setup().await;
        let proj_dir = tmp
            .path()
            .join("wiki")
            .join(ws.to_string())
            .join(proj.to_string());
        std::fs::create_dir_all(&proj_dir).unwrap();

        // A genuine page that happens to live at `log.md` (has frontmatter).
        std::fs::write(
            proj_dir.join("log.md"),
            "---\ntitle: Collides With Ledger\n---\nframmaticpage uniquetoken\n",
        )
        .unwrap();
        // The self-describing manifest — never a page, even with frontmatter.
        std::fs::write(
            proj_dir.join("_meta.md"),
            "---\nworkspace: default\nproject: scratch\n---\nmanifesttoken here\n",
        )
        .unwrap();
        // A raw ledger (no frontmatter) — still skipped.
        std::fs::write(
            proj_dir.join("log-2026-06.md"),
            "## [t] evt | x\nrawledgertoken\n",
        )
        .unwrap();
        // An OKF-conformed ledger: the migration stamps frontmatter on
        // every .md, ledgers included. Still a ledger, still skipped.
        std::fs::write(
            proj_dir.join("log-2026-07.md"),
            "---\ntype: Note\ngenerated:\n  by: process:ai-memory/2.0.0\n---\n\
             ## [t] evt | x\nstampedledgertoken\n",
        )
        .unwrap();

        let handle = WatcherHandle::start(wiki.clone()).unwrap();
        reconcile(
            &wiki,
            &mut MissingStreaks::new(),
            &mut IndexedFingerprints::new(),
        )
        .await
        .unwrap();

        let page_hits = store
            .reader
            .search_pages("uniquetoken".into(), 5, None)
            .await
            .unwrap();
        assert_eq!(
            page_hits.len(),
            1,
            "frontmatter page named log.md must be indexed"
        );
        assert_eq!(page_hits[0].path.as_str(), "log.md");

        let meta_hits = store
            .reader
            .search_pages("manifesttoken".into(), 5, None)
            .await
            .unwrap();
        assert!(
            meta_hits.is_empty(),
            "_meta.md manifest must not be indexed"
        );

        let ledger_hits = store
            .reader
            .search_pages("rawledgertoken".into(), 5, None)
            .await
            .unwrap();
        assert!(
            ledger_hits.is_empty(),
            "raw ledger (no frontmatter) must not be indexed"
        );

        // Regression: before this check looked past the frontmatter fence,
        // an OKF-migrated ledger was indexed as a page. Every hook
        // `append_event` then superseded it, writing the whole (ever
        // growing) ledger body as a new `pages` row — a store that grew
        // into the gigabytes within days.
        let stamped_hits = store
            .reader
            .search_pages("stampedledgertoken".into(), 5, None)
            .await
            .unwrap();
        assert!(
            stamped_hits.is_empty(),
            "OKF-conformed ledger (frontmatter + log entries) must not be indexed"
        );

        handle.shutdown().await;
        drop(store);
    }

    /// `_META.md` / `_Meta.md` are the same file as `_meta.md` on APFS and
    /// NTFS, which is why the writer folds case via `aliases_scope_manifest`
    /// (#462). The watcher's reserved-name check is exact-match, so a
    /// case variant on a case-sensitive filesystem is indexed as an ordinary
    /// page — a row at a path the writer refuses to manage.
    #[test]
    fn is_manifest_filename_folds_case_like_the_writer() {
        for name in ["_meta.md", "_META.md", "_Meta.md", "notes/_meta.md"] {
            assert!(
                is_manifest_filename(&PagePath::new(name).unwrap()),
                "{name} must be treated as the scope manifest"
            );
        }
        for name in [
            "notes/meta.md",
            "notes/_Meta.md",
            "_metadata.md",
            "_meta.md.bak",
            "bootstrap.md",
        ] {
            assert!(
                !is_manifest_filename(&PagePath::new(name).unwrap()),
                "{name} is not the scope manifest"
            );
        }
    }

    /// Defence: an attacker who can write to wiki/ shouldn't be able
    /// to make the watcher index arbitrary files via symlinks.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn walk_markdown_skips_symlinks() {
        let tmp = TempDir::new().unwrap();
        let proj_root = tmp.path().join("proj");
        std::fs::create_dir_all(&proj_root).unwrap();

        // A real file (should be picked up).
        std::fs::write(proj_root.join("real.md"), "real content\n").unwrap();

        // A "secret" file outside the project root.
        let secret = tmp.path().join("secret.md");
        std::fs::write(&secret, "this is sensitive\n").unwrap();

        // Plant a symlink inside proj/ pointing at the outside file.
        if !create_test_symlink_file(&secret, &proj_root.join("symlinked.md")) {
            return;
        }

        let found = walk_markdown(&proj_root).unwrap();
        let names: Vec<_> = found.iter().map(|p| p.as_str().to_string()).collect();
        assert!(names.contains(&"real.md".to_string()), "real file present");
        assert!(
            !names.contains(&"symlinked.md".to_string()),
            "symlink to outside file must be skipped; got: {names:?}"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn walk_markdown_skips_linked_directories_and_their_ledgers() {
        let tmp = TempDir::new().unwrap();
        let project = tmp.path().join("project");
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(project.join("control.md"), "control\n").unwrap();
        std::fs::write(outside.join("page.md"), "outside page\n").unwrap();
        std::fs::write(
            outside.join("log-2026-10.md"),
            "## [2026-10-01T00:00:00Z] stop | outside ledger\n",
        )
        .unwrap();
        if !create_test_symlink_dir(&outside, &project.join("linked")) {
            return;
        }

        let found = walk_markdown(&project).unwrap();
        assert_eq!(found, vec![PagePath::new("control.md").unwrap()]);
    }

    /// Direct notify events must use the same symlink guard as full-tree walks;
    /// otherwise a symlinked markdown file can be opened before reconciliation
    /// gets a chance to skip it.
    #[test]
    fn shared_link_like_helper_accepts_regular_files_and_directories() {
        let tmp = TempDir::new().unwrap();
        let directory = tmp.path().join("directory");
        let file = tmp.path().join("file.md");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(&file, "control").unwrap();
        assert!(!crate::confinement::is_link_like(
            &std::fs::symlink_metadata(directory).unwrap()
        ));
        assert!(!crate::confinement::is_link_like(
            &std::fs::symlink_metadata(file).unwrap()
        ));
    }

    #[cfg(any(unix, windows))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn direct_file_event_skips_symlink() {
        let (tmp, store, wiki, ws, proj) = setup().await;
        let proj_dir = tmp
            .path()
            .join("wiki")
            .join(ws.to_string())
            .join(proj.to_string());
        std::fs::create_dir_all(&proj_dir).unwrap();

        let secret = tmp.path().join("outside-secret.md");
        std::fs::write(&secret, "directsymlinksecret should not index\n").unwrap();

        let symlink = proj_dir.join("symlinked.md");
        if !create_test_symlink_file(&secret, &symlink) {
            return;
        }

        handle_event(
            &wiki,
            EventKind::Create(notify::event::CreateKind::File),
            &symlink,
        )
        .await;

        let hits = store
            .reader
            .search_pages("directsymlinksecret".into(), 5, None)
            .await
            .unwrap();
        assert!(hits.is_empty(), "direct symlink event must not be indexed");
    }

    // --- #929: watcher-driven rewrites get embedded ---

    /// A page rewritten through the watcher's `reindex_page` path (an
    /// external editor overwriting an already-imported file) must get its
    /// new version embedded the same way a brand-new file does — without a
    /// manual `ai-memory embed`. Before the fix, only `Wiki::write_page`
    /// (the API path) embedded; `reindex_page_locked` upserted the new
    /// version and stopped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reindex_embeds_a_rewritten_page_without_manual_embed() {
        let (tmp, store, wiki, ws, proj) = setup().await;
        let embedder: Arc<dyn ai_memory_llm::Embedder> =
            Arc::new(ai_memory_llm::SyntheticEmbedder::new(32));
        let wiki = wiki.with_embedder(embedder);

        let proj_dir = tmp
            .path()
            .join("wiki")
            .join(ws.to_string())
            .join(proj.to_string());
        std::fs::create_dir_all(&proj_dir).unwrap();
        let target = proj_dir.join("rewrite.md");
        std::fs::write(&target, "alpha bravo original\n").unwrap();

        let path = PagePath::new("rewrite.md").unwrap();
        let id1 = wiki.reindex_page(ws, proj, path.clone()).await.unwrap();
        let embedded = store
            .reader
            .embedded_page_ids(ws, proj, "synthetic".into(), "bag-of-words-v1".into(), 32)
            .await
            .unwrap();
        assert!(
            embedded.contains(&id1),
            "a new file indexed by the watcher must be embedded"
        );

        // Rewrite: same path, new body. `upsert_page` supersedes (mints a
        // new id) rather than short-circuiting, because the body changed.
        std::fs::write(&target, "charlie delta rewritten\n").unwrap();
        let id2 = wiki.reindex_page(ws, proj, path.clone()).await.unwrap();
        assert_ne!(id1, id2, "a body change must supersede, not short-circuit");

        let embedded = store
            .reader
            .embedded_page_ids(ws, proj, "synthetic".into(), "bag-of-words-v1".into(), 32)
            .await
            .unwrap();
        assert!(
            embedded.contains(&id2),
            "the rewritten version must be embedded without a manual `ai-memory embed`"
        );
    }

    /// A no-op reindex (unchanged content, which is what every 30s
    /// reconcile pass does for a stable tree) must NOT re-embed. Otherwise
    /// every configured embedder would pay for the whole wiki's embedding
    /// cost every `RECONCILE_INTERVAL`, forever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reindex_does_not_reembed_an_unchanged_page() {
        let (tmp, _store, wiki, ws, proj) = setup().await;
        let embedder: Arc<dyn ai_memory_llm::Embedder> =
            Arc::new(ai_memory_llm::SyntheticEmbedder::new(32));
        let wiki = wiki.with_embedder(embedder);

        let proj_dir = tmp
            .path()
            .join("wiki")
            .join(ws.to_string())
            .join(proj.to_string());
        std::fs::create_dir_all(&proj_dir).unwrap();
        let target = proj_dir.join("stable.md");
        std::fs::write(&target, "stabletoken unchanged\n").unwrap();

        let path = PagePath::new("stable.md").unwrap();
        let id1 = wiki.reindex_page(ws, proj, path.clone()).await.unwrap();
        let id2 = wiki.reindex_page(ws, proj, path.clone()).await.unwrap();
        assert_eq!(
            id1, id2,
            "unchanged content must short-circuit to the same id"
        );
    }

    // --- #929: reconcile-delete safety net (opt-in tombstone-on-missing-file) ---

    fn proj_dir(tmp: &TempDir, ws: WorkspaceId, proj: ProjectId) -> std::path::PathBuf {
        tmp.path()
            .join("wiki")
            .join(ws.to_string())
            .join(proj.to_string())
    }

    /// `setup()` with the reconcile-delete safety net opted in. Kept separate
    /// from `setup()` so every other watcher test keeps exercising the
    /// default-off path unchanged.
    async fn setup_reconcile_delete() -> (TempDir, Store, Wiki, WorkspaceId, ProjectId) {
        let (tmp, store, wiki, ws, proj) = setup().await;
        (
            tmp,
            store,
            wiki.with_reconcile_tombstones_deleted_pages(true),
            ws,
            proj,
        )
    }

    /// Write `body` at `path` under the project directory and index it,
    /// returning the resulting `PageId`.
    async fn write_and_index(
        wiki: &Wiki,
        tmp: &TempDir,
        ws: WorkspaceId,
        proj: ProjectId,
        path: &str,
        body: &str,
    ) -> PageId {
        let dir = proj_dir(tmp, ws, proj);
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, body).unwrap();
        wiki.reindex_page(ws, proj, PagePath::new(path).unwrap())
            .await
            .unwrap()
    }

    /// With the feature at its default (off), a page whose file disappears is
    /// never tombstoned, no matter how many reconcile passes run — reconcile's
    /// behavior is unchanged from before this feature existed (#929).
    #[tokio::test]
    async fn reconcile_delete_disabled_by_default_never_tombstones_a_missing_page() {
        let (tmp, store, wiki, ws, proj) = setup().await;
        let path = PagePath::new("gone.md").unwrap();
        let id = write_and_index(&wiki, &tmp, ws, proj, path.as_str(), "here for now").await;
        std::fs::remove_file(proj_dir(&tmp, ws, proj).join(path.as_str())).unwrap();

        let mut streaks = MissingStreaks::new();
        for _ in 0..5 {
            let stats = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
                .await
                .unwrap();
            assert_eq!(stats.tombstoned_missing, 0);
        }
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                .await
                .unwrap(),
            Some(id),
            "deletions still require `ai-memory delete-page` when the feature is off",
        );
    }

    /// The core happy path, and the two-pass bite-check: the first pass a
    /// page's file is found missing must NOT tombstone it (streak = 1); only
    /// the second CONSECUTIVE pass does (design item #5).
    #[tokio::test]
    async fn reconcile_delete_tombstones_only_after_two_consecutive_missing_passes() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let path = PagePath::new("gone.md").unwrap();
        let id = write_and_index(&wiki, &tmp, ws, proj, path.as_str(), "here for now").await;
        // A control page that stays present the whole test, so the scope's
        // walk is never literally empty (S3, #929 review: an empty walk with
        // a non-empty snapshot is its own, unconditional breaker trip).
        write_and_index(&wiki, &tmp, ws, proj, "control.md", "always here").await;

        let mut streaks = MissingStreaks::new();
        let baseline = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(baseline.tombstoned_missing, 0);

        std::fs::remove_file(proj_dir(&tmp, ws, proj).join(path.as_str())).unwrap();

        let first_miss = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(
            first_miss.tombstoned_missing, 0,
            "one missing pass must not be enough"
        );
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                .await
                .unwrap(),
            Some(id),
            "still latest after only one missing pass",
        );

        let second_miss = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(
            second_miss.tombstoned_missing, 1,
            "two consecutive missing passes must tombstone"
        );
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                .await
                .unwrap(),
            None,
        );
    }

    #[tokio::test]
    async fn reconcile_delete_counts_only_files_the_walk_can_return() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        // Three live rows skipped by the walk plus one real deletion used
        // to exceed the breaker threshold of three for this five-page wiki.
        let pages = [
            "legacy/one",
            "legacy/two",
            "legacy/three",
            "notes/live.md",
            "notes/gone.md",
        ];
        for path in pages {
            write_and_index(&wiki, &tmp, ws, proj, path, "indexed").await;
        }
        std::fs::remove_file(proj_dir(&tmp, ws, proj).join("notes/gone.md")).unwrap();

        let mut streaks = MissingStreaks::new();
        for expected in [0, 1] {
            let stats = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
                .await
                .unwrap();
            assert_eq!(stats.circuit_broken_scopes, 0);
            assert_eq!(stats.tombstoned_missing, expected);
        }
        for path in pages {
            let latest = store
                .reader
                .latest_page_id_by_ids(ws, proj, path.into())
                .await
                .unwrap();
            assert_eq!(latest.is_some(), path != "notes/gone.md", "{path}");
        }
    }

    /// `could_have_been_walked` (design item #1, plus the B2 sessions
    /// exclusion) is the path-only filter applied to the DB-side candidate
    /// snapshot, mirroring the walk's own skip rules. `_pending/` sidecars
    /// can never even reach it as a candidate — `reindex_page` itself
    /// refuses to index one (see `refusing to index pending proposal
    /// sidecar` in `wiki.rs`) — so this unit test is the only way to
    /// exercise that branch directly.
    #[test]
    fn could_have_been_walked_excludes_every_reserved_shape() {
        let session_path = format!("sessions/{}.md", ai_memory_core::SessionId::new());
        for excluded in [
            "_pending",
            "_pending/draft.md",
            "_pending/review-bot/notes.md",
            "bootstrap.md",
            "_meta.md",
            "notes/_meta.md",
            "notes/extensionless",
            "notes/upper.MD",
            "notes/.ai-memory-tmp.draft.md",
            "log.md",
            "log-2024-01.md",
            session_path.as_str(),
        ] {
            assert!(
                !could_have_been_walked(&PagePath::new(excluded).unwrap()),
                "{excluded} must never be a reconcile-delete candidate",
            );
        }
        // "sessions/abc.md" does NOT parse as a `SessionId` (not a UUID), so
        // it is an ordinary page shape, not a session summary — proving the
        // exclusion is keyed on `session_id_for_page`, not merely the
        // `sessions/` prefix.
        for included in ["notes/plan.md", "sessions/abc.md", "log-review.md"] {
            assert!(
                could_have_been_walked(&PagePath::new(included).unwrap()),
                "{included} is an ordinary page and must remain a candidate",
            );
        }
    }

    /// Reserved/indexed-but-unwalked paths (design item #1) are never
    /// candidates, even across many consecutive passes with their files gone:
    /// `bootstrap.md` and a legacy ledger row (`log.md`-shaped). Unlike the
    /// walk, `reindex_page` does not itself refuse these two paths, so they
    /// can be indexed rows exactly the way an older store or a direct API
    /// write could leave them.
    #[tokio::test]
    async fn reconcile_delete_reserved_paths_are_never_candidates() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let paths = ["bootstrap.md", "log.md"];
        let mut ids = Vec::new();
        for p in paths {
            let id = write_and_index(&wiki, &tmp, ws, proj, p, "reserved-shaped content").await;
            ids.push((PagePath::new(p).unwrap(), id));
            std::fs::remove_file(proj_dir(&tmp, ws, proj).join(p)).unwrap();
        }

        let mut streaks = MissingStreaks::new();
        for _ in 0..5 {
            let stats = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
                .await
                .unwrap();
            assert_eq!(stats.tombstoned_missing, 0);
        }
        for (path, id) in ids {
            assert_eq!(
                store
                    .reader
                    .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                    .await
                    .unwrap(),
                Some(id),
                "{path} must never be treated as deletion evidence",
            );
        }
    }

    /// An atomic-save pattern (delete-then-recreate) must survive: if the
    /// file is back by the very next pass, the streak clears and nothing is
    /// ever tombstoned — the two-pass requirement plus this reappearance
    /// check is what makes that safe beyond the existing debounce window.
    #[tokio::test]
    async fn reconcile_delete_atomic_save_pattern_survives() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let path = PagePath::new("flaky.md").unwrap();
        let id1 = write_and_index(&wiki, &tmp, ws, proj, path.as_str(), "v1").await;
        // Control page (S3, #929 review): without it, the scope's walk goes
        // fully empty the moment `flaky.md` is missing, and the survival this
        // test checks for would be explained by the empty-walk breaker
        // tripping rather than by the streak/reappearance mechanism it's
        // actually meant to exercise.
        write_and_index(&wiki, &tmp, ws, proj, "control.md", "always here").await;

        let mut streaks = MissingStreaks::new();
        reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();

        // Pass N: file momentarily missing (streak = 1).
        std::fs::remove_file(proj_dir(&tmp, ws, proj).join(path.as_str())).unwrap();
        let miss = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(miss.tombstoned_missing, 0);

        // Recreated before the next pass — the "atomic save" completing.
        let id2 = write_and_index(&wiki, &tmp, ws, proj, path.as_str(), "v2").await;
        assert_ne!(id1, id2, "a content change mints a new version");
        let recovered = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(recovered.tombstoned_missing, 0);

        // One more pass with the file still present must not retroactively
        // tombstone anything either — the streak was cleared, not merely paused.
        let stable = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(stable.tombstoned_missing, 0);
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                .await
                .unwrap(),
            Some(id2),
        );
    }

    /// S4 (#929 review): the test above recreates the file with DIFFERENT
    /// content, so it never actually proves the streak was CLEARED by the
    /// SAME page reappearing — a new `PageId` alone (via the `streak.0 !=
    /// *id` restart in `reconcile_missing_pages`) would make that test pass
    /// even if the "found in `walked`" clearing loop were deleted entirely.
    /// This test forces the identical-content path: missing (streak = 1) ->
    /// present again with the SAME body (so `upsert_page`'s content
    /// short-circuit returns the SAME id, exercising the presence-clears-
    /// streak branch specifically) -> missing again (must restart at
    /// streak = 1, not continue to 2) -> not tombstoned; a further pass
    /// still missing then reaches streak = 2 and IS tombstoned — proving two
    /// FRESH consecutive misses were required, not two misses ever observed.
    #[tokio::test]
    async fn reconcile_delete_streak_clears_on_identical_content_reappearance() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let path = PagePath::new("flaky-identical.md").unwrap();
        let id = write_and_index(&wiki, &tmp, ws, proj, path.as_str(), "same body always").await;
        // Control page (S3, #929 review — see the other test's comment).
        write_and_index(&wiki, &tmp, ws, proj, "control.md", "always here").await;

        let mut streaks = MissingStreaks::new();
        reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();

        // Miss #1.
        std::fs::remove_file(proj_dir(&tmp, ws, proj).join(path.as_str())).unwrap();
        let first_miss = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(first_miss.tombstoned_missing, 0, "streak = 1, not enough");

        // Reappears with IDENTICAL content: `upsert_page`'s sha256
        // short-circuit returns the SAME id, so this exercises "found in
        // `walked`" clearing a streak, not the `streak.0 != *id` restart.
        let same_id =
            write_and_index(&wiki, &tmp, ws, proj, path.as_str(), "same body always").await;
        assert_eq!(
            same_id, id,
            "precondition: identical content must not mint a new id"
        );
        let recovered = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(recovered.tombstoned_missing, 0);

        // Missing again: this must be a FRESH streak (= 1), not a
        // continuation (which would already be 2 and tombstone here).
        std::fs::remove_file(proj_dir(&tmp, ws, proj).join(path.as_str())).unwrap();
        let second_streak_first_miss =
            reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
                .await
                .unwrap();
        assert_eq!(
            second_streak_first_miss.tombstoned_missing, 0,
            "the streak must have restarted at 1, not continued to 2"
        );
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                .await
                .unwrap(),
            Some(id),
            "still latest after only one fresh missing pass"
        );

        // Still missing, second FRESH consecutive pass: now it tombstones.
        let second_streak_second_miss =
            reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
                .await
                .unwrap();
        assert_eq!(second_streak_second_miss.tombstoned_missing, 1);
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                .await
                .unwrap(),
            None,
        );
    }

    #[tokio::test]
    async fn reconcile_delete_forgets_a_miss_when_the_project_moves_away_and_back() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let other = store.writer.get_or_create_workspace("other").await.unwrap();
        let id = write_and_index(&wiki, &tmp, ws, proj, "note.md", "same body").await;
        // Keep the empty-walk breaker out of both missing passes.
        write_and_index(&wiki, &tmp, ws, proj, "control.md", "always here").await;
        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();

        std::fs::remove_file(proj_dir(&tmp, ws, proj).join("note.md")).unwrap();
        let first = reconcile(&wiki, &mut streaks, &mut fingerprints)
            .await
            .unwrap();
        assert_eq!(first.tombstoned_missing, 0);
        assert_eq!(streaks.len(), 1);

        // A workspace move preserves the page ID. The intervening pass must
        // break the old streak even though it sees the page in another scope.
        wiki.move_project_workspace(proj, ws, other, None)
            .await
            .unwrap();
        std::fs::write(proj_dir(&tmp, other, proj).join("note.md"), "same body").unwrap();
        let present = reconcile(&wiki, &mut streaks, &mut fingerprints)
            .await
            .unwrap();
        assert_eq!(present.tombstoned_missing, 0);
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(other, proj, "note.md".into())
                .await
                .unwrap(),
            Some(id)
        );

        wiki.move_project_workspace(proj, other, ws, None)
            .await
            .unwrap();
        std::fs::remove_file(proj_dir(&tmp, ws, proj).join("note.md")).unwrap();
        let fresh = reconcile(&wiki, &mut streaks, &mut fingerprints)
            .await
            .unwrap();
        assert_eq!(fresh.tombstoned_missing, 0, "first miss after moving back");
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, "note.md".into())
                .await
                .unwrap(),
            Some(id)
        );
        let second = reconcile(&wiki, &mut streaks, &mut fingerprints)
            .await
            .unwrap();
        assert_eq!(second.tombstoned_missing, 1);
    }

    /// Circuit breaker (design item #4): when most of a scope's candidates
    /// look missing in one pass, nothing is tombstoned and a `warn` fires —
    /// that shape is far more likely a walk/mount problem than genuine mass
    /// deletion. Bite-check: with the breaker removed, this test fails
    /// (verified manually while writing it, then restored).
    #[tokio::test]
    async fn reconcile_delete_circuit_breaker_blocks_when_most_candidates_vanish() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let mut ids = Vec::new();
        for i in 0..10 {
            let p = format!("bulk/{i}.md");
            let id = write_and_index(&wiki, &tmp, ws, proj, &p, "bulk content").await;
            ids.push((PagePath::new(p).unwrap(), id));
        }

        let mut streaks = MissingStreaks::new();
        reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();

        // 60% vanish in one pass.
        for (path, _) in ids.iter().take(6) {
            std::fs::remove_file(proj_dir(&tmp, ws, proj).join(path.as_str())).unwrap();
        }
        for pass in 0..3 {
            let stats = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
                .await
                .unwrap();
            assert_eq!(
                stats.tombstoned_missing, 0,
                "pass {pass}: the breaker must block every one of the 6 missing pages"
            );
            assert_eq!(stats.circuit_broken_scopes, 1, "pass {pass}");
        }
        for (path, id) in &ids {
            assert_eq!(
                store
                    .reader
                    .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                    .await
                    .unwrap(),
                Some(*id),
                "{path} must survive a tripped breaker",
            );
        }
    }

    /// Control for the breaker test: a small fraction missing (well under
    /// `max(3, 50%)`) proceeds normally and tombstones after two consecutive
    /// passes, exactly like the non-bulk case.
    #[tokio::test]
    async fn reconcile_delete_circuit_breaker_does_not_block_a_small_fraction() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let mut ids = Vec::new();
        for i in 0..10 {
            let p = format!("bulk/{i}.md");
            let id = write_and_index(&wiki, &tmp, ws, proj, &p, "bulk content").await;
            ids.push((PagePath::new(p).unwrap(), id));
        }

        let mut streaks = MissingStreaks::new();
        reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();

        // 10% vanish: well under the breaker threshold (max(3, 50%) = 5 of 10).
        let (missing_path, _missing_id) = ids[0].clone();
        std::fs::remove_file(proj_dir(&tmp, ws, proj).join(missing_path.as_str())).unwrap();

        let first = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(first.circuit_broken_scopes, 0);
        assert_eq!(first.tombstoned_missing, 0, "first missing pass");

        let second = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(second.circuit_broken_scopes, 0);
        assert_eq!(
            second.tombstoned_missing, 1,
            "second consecutive missing pass"
        );
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, missing_path.as_str().to_string())
                .await
                .unwrap(),
            None,
        );
        for (path, id) in ids.iter().skip(1) {
            assert_eq!(
                store
                    .reader
                    .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                    .await
                    .unwrap(),
                Some(*id),
                "{path} was never missing",
            );
        }
    }

    /// S3 (#929 review): an empty (but NOT partial/`NotFound`) walk is always
    /// suspect, even for a scope too small to ever trip the `max(3, 50%)`
    /// math — 2 candidates, both missing, is only 100% but the absolute
    /// floor of 3 never trips. This is the "directory exists but came back
    /// empty" mount-failure signature (an unmounted volume, a bind-mount
    /// briefly resolving to an empty stub): the walk succeeds (no
    /// `NotFound`, so `walk_partial` is false) but finds nothing at all.
    #[tokio::test]
    async fn reconcile_delete_circuit_breaker_trips_on_empty_walk_even_for_a_small_scope() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let mut ids = Vec::new();
        for i in 0..2 {
            let p = format!("small/{i}.md");
            let id = write_and_index(&wiki, &tmp, ws, proj, &p, "small scope content").await;
            ids.push((PagePath::new(p).unwrap(), id));
        }

        let mut streaks = MissingStreaks::new();
        reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();

        // Both files vanish, but the directory itself stays put — an
        // ordinary (non-partial) walk that simply finds nothing.
        for (path, _) in &ids {
            std::fs::remove_file(proj_dir(&tmp, ws, proj).join(path.as_str())).unwrap();
        }
        for pass in 0..3 {
            let stats = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
                .await
                .unwrap();
            assert_eq!(
                stats.tombstoned_missing, 0,
                "pass {pass}: an empty walk must never be treated as evidence, however small \
                 the scope"
            );
            assert_eq!(stats.circuit_broken_scopes, 1, "pass {pass}");
        }
        for (path, id) in &ids {
            assert_eq!(
                store
                    .reader
                    .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                    .await
                    .unwrap(),
                Some(*id),
                "{path} must survive an empty-walk breaker trip",
            );
        }
    }

    /// Partial walk (design item #3): the whole project directory vanishing
    /// mid-pass (a git checkout, a bind-mount hiccup) must not be treated as
    /// every page under it having been deleted. Restoring the directory lets
    /// the very next pass proceed normally — the reappear-after-restore case.
    #[tokio::test]
    async fn reconcile_delete_partial_walk_skips_a_scope_whose_project_directory_vanished() {
        let (tmp, store, wiki, ws, proj) = setup_reconcile_delete().await;
        let path = PagePath::new("survivor.md").unwrap();
        let id = write_and_index(&wiki, &tmp, ws, proj, path.as_str(), "still around").await;

        let dir = proj_dir(&tmp, ws, proj);
        let mut streaks = MissingStreaks::new();
        reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();

        // Simulate the whole project directory vanishing mid-walk (walk_partial
        // becomes true because `walk_markdown_partial`'s own root read fails).
        std::fs::remove_dir_all(&dir).unwrap();
        for pass in 0..3 {
            let stats = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
                .await
                .unwrap();
            assert_eq!(
                stats.tombstoned_missing, 0,
                "pass {pass}: a partial walk must never produce deletion evidence"
            );
        }
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                .await
                .unwrap(),
            Some(id),
            "the page must survive many passes of a vanished project directory",
        );

        // Restore: the directory and file come back, and reconcile resumes
        // ordinary behavior instead of carrying over any partial-pass state.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(path.as_str()), "still around").unwrap();
        let restored = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(restored.tombstoned_missing, 0);
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj, path.as_str().to_string())
                .await
                .unwrap(),
            Some(id),
        );
    }

    /// S1 (#929 review): a partial walk's ABSENCE evidence is suspect, but
    /// its PRESENCE evidence is not — a page the walk actually found, even
    /// during a partial pass, must still clear an earlier streak. Otherwise
    /// a page that legitimately reappeared could be tombstoned later purely
    /// because an unrelated directory's `NotFound` earlier suppressed the
    /// clearing that presence should have triggered.
    ///
    /// Calls `reconcile_missing_pages` directly rather than orchestrating a
    /// real partial walk through the filesystem: a subdirectory deleted
    /// *before* `reconcile()` runs is never even listed by `read_dir`, so it
    /// produces no `NotFound` at all (that's only reachable via a genuine
    /// race — the directory vanishing *during* the walk, mid-traversal,
    /// which a single-threaded test cannot deterministically force). Driving
    /// the function directly exercises the exact contract instead.
    #[tokio::test]
    async fn reconcile_delete_partial_walk_still_clears_streaks_for_pages_it_did_find() {
        let (tmp, _store, wiki, ws, proj) = setup_reconcile_delete().await;
        let path = PagePath::new("flaky.md").unwrap();
        let id = write_and_index(&wiki, &tmp, ws, proj, path.as_str(), "here").await;

        // Seed a pre-existing streak of 1, as if an earlier complete pass had
        // already observed this exact page missing once.
        let mut streaks = MissingStreaks::new();
        streaks.insert((ws, proj, path.clone()), (id, 1));

        let snapshot = vec![(id, path.clone())];
        let mut walked: HashSet<PagePath> = HashSet::new();
        walked.insert(path.clone());
        let mut stats = ReconcileStats::default();

        // This pass is partial (some unrelated directory vanished elsewhere
        // in the scope), but it DID find this exact page present.
        reconcile_missing_pages(
            &wiki,
            ws,
            proj,
            &snapshot,
            &walked,
            true,
            &mut streaks,
            &mut stats,
        )
        .await;

        assert!(
            !streaks.contains_key(&(ws, proj, path.clone())),
            "presence evidence from a partial walk must still clear the streak"
        );
        assert_eq!(stats.tombstoned_missing, 0);

        // Bite-check performed manually while writing this test: hoisting
        // the clearing loop back inside the `if walk_partial { return; }`
        // branch (the pre-S1 shape) makes this assertion fail, since the
        // seeded streak survives untouched.
    }

    /// The snapshot is empty when the store read for it failed. The walk still
    /// saw the page on disk, so its streak must not survive the pass.
    #[tokio::test]
    async fn reconcile_delete_empty_snapshot_still_clears_streaks_for_walked_pages() {
        let (tmp, _store, wiki, ws, proj) = setup_reconcile_delete().await;
        let present = PagePath::new("present.md").unwrap();
        let absent = PagePath::new("absent.md").unwrap();
        let id = write_and_index(&wiki, &tmp, ws, proj, present.as_str(), "here").await;
        let mut streaks = MissingStreaks::new();
        streaks.insert((ws, proj, present.clone()), (id, 1));
        streaks.insert((ws, proj, absent.clone()), (id, 1));

        reconcile_missing_pages(
            &wiki,
            ws,
            proj,
            &[],
            &HashSet::from([present.clone()]),
            false,
            &mut streaks,
            &mut ReconcileStats::default(),
        )
        .await;

        assert!(!streaks.contains_key(&(ws, proj, present)));
        assert_eq!(streaks.get(&(ws, proj, absent)), Some(&(id, 1)));
    }

    /// Cross-project isolation (the same adversarial shape #929's rejected
    /// prior attempt was tested against): two projects with a page at the
    /// same relative path, only one of which loses its file, must not let
    /// one project's missing-page streak or tombstone affect the other's.
    #[tokio::test]
    async fn reconcile_delete_cross_project_isolation() {
        let (tmp, store, wiki, ws, proj_a) = setup_reconcile_delete().await;
        let proj_b = store
            .writer
            .get_or_create_project(ws, "scratch-b", None)
            .await
            .unwrap();
        let path = PagePath::new("shared/name.md").unwrap();
        let _id_a = write_and_index(&wiki, &tmp, ws, proj_a, path.as_str(), "project a").await;
        let id_b = write_and_index(&wiki, &tmp, ws, proj_b, path.as_str(), "project b").await;
        // Control page in proj_a (S3, #929 review): keeps that scope's walk
        // from being literally empty once `shared/name.md` goes missing,
        // which would otherwise trip the unconditional empty-walk breaker.
        write_and_index(&wiki, &tmp, ws, proj_a, "control.md", "always here").await;

        let mut streaks = MissingStreaks::new();
        reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        std::fs::remove_file(proj_dir(&tmp, ws, proj_a).join(path.as_str())).unwrap();

        reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        let final_stats = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
            .await
            .unwrap();
        assert_eq!(final_stats.tombstoned_missing, 1);

        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj_a, path.as_str().to_string())
                .await
                .unwrap(),
            None,
            "project A's page was tombstoned",
        );
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj_b, path.as_str().to_string())
                .await
                .unwrap(),
            Some(id_b),
            "project B's identically-pathed page must survive untouched",
        );
    }

    /// B2 (#929 review): a same-workspace `move-session` re-home can leave a
    /// session page's DB row live in the destination project with no file
    /// there. Reproduced end to end through the real bug, not a synthetic
    /// row edit: the session's own record already says it lives in
    /// `proj_b` (so `Wiki::move_session_page(from=(ws,proj_b),
    /// to=(ws,proj_b), ...)` sees `from == to` and skips the file step
    /// entirely — see its doc comment), while its `sessions/<id>.md` page
    /// is a straggler still sitting in `proj_a`. `ops::move_session`'s
    /// page re-stamp is keyed purely on path + "not already in the target
    /// scope", not on `from`, so it sweeps that straggler page into
    /// `proj_b` regardless — leaving a live, correct row at `proj_b` with
    /// no file there, ever. This is a separate, pre-existing bug in
    /// `move-session`'s file relocation (not fixed here); this test only
    /// proves the reconcile-delete safety net's `sessions/*.md` exclusion
    /// keeps it from destroying that page.
    #[tokio::test]
    async fn reconcile_delete_never_tombstones_a_session_page_orphaned_by_move_session() {
        let (tmp, store, wiki, ws, proj_a) = setup_reconcile_delete().await;
        let proj_b = store
            .writer
            .get_or_create_project(ws, "scratch-b", None)
            .await
            .unwrap();
        let sid = ai_memory_core::SessionId::new();
        // The session's own record already lives in proj_b.
        store
            .writer
            .begin_session(ai_memory_core::NewSession {
                occurred_at: None,
                id: sid,
                workspace_id: ws,
                project_id: proj_b,
                agent_kind: ai_memory_core::AgentKind::ClaudeCode,
                cwd: None,
                actor_user: None,
                origin: None,
                lineage: None,
            })
            .await
            .unwrap();
        // Its page is a straggler, still in proj_a.
        let page_path = format!("sessions/{sid}.md");
        let page_id = write_and_index(&wiki, &tmp, ws, proj_a, &page_path, "session summary").await;
        // A control page that actually lives in proj_b, so proj_b's on-disk
        // directory exists and its walk is complete (not partial) — without
        // this, an absent proj_b directory would make the walk itself hit
        // `NotFound` and get skipped by the PARTIAL-walk guard (design item
        // #3) instead of by the sessions exclusion this test means to
        // isolate. Confirmed by disabling the sessions exclusion locally
        // while writing this test: without a proj_b control page the test
        // still passed for the wrong reason (partial walk), and only
        // failed as expected once this control page made the walk complete.
        write_and_index(&wiki, &tmp, ws, proj_b, "control.md", "always here").await;

        // The from==to re-home: the store sweeps the straggler page row into
        // proj_b, and (since #2137) the wiki follows those swept rows and
        // relocates the straggler file from proj_a into proj_b too, so the
        // move no longer leaves an orphaned row behind (see
        // `ops::move_session`'s `rehome` branch and
        // `Wiki::plan_session_page_files`).
        let outcome = wiki
            .move_session_page(
                sid,
                (ws, proj_b),
                (ws, proj_b),
                ai_memory_store::PagesMode::Move,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            outcome.summary.page_versions_moved, 1,
            "precondition: the page re-stamp must have actually run"
        );
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj_b, page_path.as_str().to_string())
                .await
                .unwrap(),
            Some(page_id),
            "precondition: the page row now lives in proj_b",
        );
        assert!(
            proj_dir(&tmp, ws, proj_b).join(&page_path).exists(),
            "precondition: #2137 relocated the straggler file into proj_b",
        );
        assert!(
            !proj_dir(&tmp, ws, proj_a).join(&page_path).exists(),
            "precondition: the straggler file no longer lingers in proj_a",
        );
        // Delete proj_b's file on disk to reproduce the fileless session page
        // this guard protects: whatever absents a session page's file (an
        // external delete, a race, a crash mid-move), its row must still never
        // become a reconcile-delete tombstone. The control page keeps proj_b's
        // walk complete, so the sessions exclusion — not a partial-walk skip —
        // is what spares it.
        std::fs::remove_file(proj_dir(&tmp, ws, proj_b).join(&page_path)).unwrap();

        let mut streaks = MissingStreaks::new();
        for pass in 0..3 {
            let stats = reconcile(&wiki, &mut streaks, &mut IndexedFingerprints::new())
                .await
                .unwrap();
            assert_eq!(
                stats.tombstoned_missing, 0,
                "pass {pass}: a session page must never be reconcile-delete candidate"
            );
        }
        assert_eq!(
            store
                .reader
                .latest_page_id_by_ids(ws, proj_b, page_path.as_str().to_string())
                .await
                .unwrap(),
            Some(page_id),
            "the orphaned-by-move-session page must survive untouched",
        );
    }

    fn install_fingerprint_probe(db_path: &std::path::Path) -> rusqlite::Connection {
        let db = rusqlite::Connection::open(db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE fingerprint_probe (deleted INTEGER, inserted INTEGER, updated INTEGER);
             INSERT INTO fingerprint_probe VALUES (0, 0, 0);
             CREATE TRIGGER fp_probe_d AFTER DELETE ON wiki_file_fingerprints
                 BEGIN UPDATE fingerprint_probe SET deleted = deleted + 1; END;
             CREATE TRIGGER fp_probe_i AFTER INSERT ON wiki_file_fingerprints
                 BEGIN UPDATE fingerprint_probe SET inserted = inserted + 1; END;
             CREATE TRIGGER fp_probe_u AFTER UPDATE ON wiki_file_fingerprints
                 BEGIN UPDATE fingerprint_probe SET updated = updated + 1; END;",
        )
        .unwrap();
        db
    }

    fn reset_fingerprint_probe(db: &rusqlite::Connection) {
        db.execute(
            "UPDATE fingerprint_probe SET deleted = 0, inserted = 0, updated = 0",
            [],
        )
        .unwrap();
    }

    fn read_fingerprint_probe(db: &rusqlite::Connection) -> (i64, i64, i64) {
        db.query_row(
            "SELECT deleted, inserted, updated FROM fingerprint_probe",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn reconcile_persists_fingerprints_across_restart_and_skips_unchanged_files() {
        let (tmp, _store, wiki, ws, proj) = setup().await;
        let dir = proj_dir(&tmp, ws, proj);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.md"), "alpha page content\n").unwrap();
        std::fs::write(dir.join("b.md"), "beta page content\n").unwrap();

        let db = install_fingerprint_probe(&tmp.path().join("db").join("memory.sqlite"));

        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();
        let mut persisted = seed_fingerprints_from_store(&wiki, &mut fingerprints).await;
        assert!(persisted.is_some());

        let first = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later,
        )
        .await
        .unwrap();
        assert_eq!((first.indexed, first.skipped_unchanged), (2, 0));
        assert_eq!(read_fingerprint_probe(&db), (0, 2, 0));

        // Simulate server restart: fresh in-memory map seeded from SQLite.
        reset_fingerprint_probe(&db);
        let mut restarted_fingerprints = IndexedFingerprints::new();
        let mut restarted_persisted =
            seed_fingerprints_from_store(&wiki, &mut restarted_fingerprints).await;
        assert!(restarted_persisted.is_some());
        let second = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut restarted_fingerprints,
            &mut restarted_persisted,
            later,
        )
        .await
        .unwrap();
        assert_eq!((second.indexed, second.skipped_unchanged), (0, 2));
        assert_eq!(
            read_fingerprint_probe(&db),
            (0, 0, 0),
            "idle restart tick must write nothing"
        );

        // Simulate offline edit while server was stopped: must still be detected
        // and update only the single edited row.
        std::fs::write(dir.join("a.md"), "alpha page content updated offline\n").unwrap();
        let mut after_edit_fingerprints = IndexedFingerprints::new();
        let mut after_edit_persisted =
            seed_fingerprints_from_store(&wiki, &mut after_edit_fingerprints).await;
        assert!(after_edit_persisted.is_some());
        let even_later = later + Duration::from_secs(60);
        let third = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut after_edit_fingerprints,
            &mut after_edit_persisted,
            even_later,
        )
        .await
        .unwrap();
        assert_eq!((third.indexed, third.skipped_unchanged), (1, 1));
        assert_eq!(
            read_fingerprint_probe(&db),
            (0, 0, 1),
            "offline edit must update only the changed row"
        );
    }

    #[tokio::test]
    async fn reconcile_delta_updates_only_edited_and_deletes_only_removed_row() {
        let (tmp, _store, wiki, ws, proj) = setup().await;
        let dir = proj_dir(&tmp, ws, proj);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.md"), "alpha v1\n").unwrap();
        std::fs::write(dir.join("b.md"), "beta v1\n").unwrap();
        std::fs::write(dir.join("c.md"), "gamma v1\n").unwrap();

        let db = install_fingerprint_probe(&tmp.path().join("db").join("memory.sqlite"));

        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();
        let mut persisted = seed_fingerprints_from_store(&wiki, &mut fingerprints).await;

        let initial = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later,
        )
        .await
        .unwrap();
        assert_eq!((initial.indexed, initial.skipped_unchanged), (3, 0));
        assert_eq!(read_fingerprint_probe(&db), (0, 3, 0));

        // Edit a single file: only that row is updated.
        reset_fingerprint_probe(&db);
        std::fs::write(dir.join("a.md"), "alpha v2 longer content\n").unwrap();
        let edited = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later + Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert_eq!((edited.indexed, edited.skipped_unchanged), (1, 2));
        assert_eq!(
            read_fingerprint_probe(&db),
            (0, 0, 1),
            "single-file edit must update only that row"
        );

        // Remove a single file: only that row is deleted.
        reset_fingerprint_probe(&db);
        std::fs::remove_file(dir.join("b.md")).unwrap();
        let removed = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later + Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert_eq!((removed.indexed, removed.skipped_unchanged), (0, 2));
        assert_eq!(
            read_fingerprint_probe(&db),
            (1, 0, 0),
            "removed file must delete only that row"
        );
        let remaining: i64 = db
            .query_row("SELECT COUNT(*) FROM wiki_file_fingerprints", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(remaining, 2);
    }

    #[tokio::test]
    async fn reconcile_retries_failed_fingerprint_save_on_next_tick_without_new_edits() {
        let (tmp, _store, wiki, ws, proj) = setup().await;
        let dir = proj_dir(&tmp, ws, proj);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.md"), "alpha v1\n").unwrap();
        std::fs::write(dir.join("b.md"), "beta v1\n").unwrap();

        let db = install_fingerprint_probe(&tmp.path().join("db").join("memory.sqlite"));

        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();
        let mut persisted = seed_fingerprints_from_store(&wiki, &mut fingerprints).await;

        reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later,
        )
        .await
        .unwrap();
        let old_len: i64 = db
            .query_row(
                "SELECT file_len FROM wiki_file_fingerprints WHERE path = 'a.md'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(old_len, "alpha v1\n".len() as i64);

        // Inject a failure on fingerprint persistence and edit `a.md`.
        reset_fingerprint_probe(&db);
        db.execute_batch(
            "CREATE TRIGGER fail_fp_update BEFORE UPDATE ON wiki_file_fingerprints
             BEGIN SELECT RAISE(ABORT, 'injected persistence failure'); END;",
        )
        .unwrap();
        let new_content = "alpha v2 with updated content\n";
        std::fs::write(dir.join("a.md"), new_content).unwrap();

        let failed_tick = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later + Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert_eq!((failed_tick.indexed, failed_tick.skipped_unchanged), (1, 1));
        assert_eq!(read_fingerprint_probe(&db), (0, 0, 0));
        let still_old_len: i64 = db
            .query_row(
                "SELECT file_len FROM wiki_file_fingerprints WHERE path = 'a.md'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            still_old_len, old_len,
            "failed persistence must leave the store untouched"
        );
        // Baseline must NOT have advanced past the failed save.
        assert_ne!(persisted.as_ref(), Some(&fingerprints));

        // Clear the injected failure and run another tick with NO new file edits.
        db.execute_batch("DROP TRIGGER fail_fp_update;").unwrap();
        let retry_tick = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later + Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert_eq!(
            (retry_tick.indexed, retry_tick.skipped_unchanged),
            (0, 2),
            "in-memory fingerprints still skip reindexing unchanged files"
        );
        assert_eq!(
            read_fingerprint_probe(&db),
            (0, 0, 1),
            "pending fingerprint update must be retried on the next tick without new edits"
        );
        let updated_len: i64 = db
            .query_row(
                "SELECT file_len FROM wiki_file_fingerprints WHERE path = 'a.md'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(updated_len, new_content.len() as i64);
        assert_eq!(persisted.as_ref(), Some(&fingerprints));

        // Subsequent idle tick writes nothing now that baseline caught up.
        reset_fingerprint_probe(&db);
        reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later + Duration::from_secs(180),
        )
        .await
        .unwrap();
        assert_eq!(read_fingerprint_probe(&db), (0, 0, 0));
    }

    #[tokio::test]
    async fn reconcile_falls_back_to_full_replace_when_startup_seed_failed() {
        let (tmp, store, wiki, ws, proj) = setup().await;
        let dir = proj_dir(&tmp, ws, proj);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.md"), "alpha v1\n").unwrap();
        std::fs::write(dir.join("b.md"), "beta v1\n").unwrap();

        // Seed the DB with a stale row that does not exist on disk.
        store
            .writer
            .replace_wiki_file_fingerprints(vec![ai_memory_store::WikiFileFingerprintRow {
                workspace_id: ws,
                project_id: proj,
                path: PagePath::new("stale.md").unwrap(),
                file_len: 10,
                mtime_secs: 1,
                mtime_nanos: 0,
                inode: 0,
                ctime_secs: 0,
                ctime_nanos: 0,
            }])
            .await
            .unwrap();

        let db = install_fingerprint_probe(&tmp.path().join("db").join("memory.sqlite"));

        // Simulate startup-seed failure: empty in-memory map and `persisted = None`.
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();
        let mut persisted: Option<IndexedFingerprints> = None;

        let recovery = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later,
        )
        .await
        .unwrap();
        assert_eq!((recovery.indexed, recovery.skipped_unchanged), (2, 0));
        // Full replacement deleted the stale row and inserted both live rows.
        assert_eq!(read_fingerprint_probe(&db), (1, 2, 0));
        assert_eq!(
            persisted.as_ref(),
            Some(&fingerprints),
            "successful fallback replacement must establish the delta baseline"
        );
        let stale_exists: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM wiki_file_fingerprints WHERE path = 'stale.md'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stale_exists, 0);

        // Subsequent tick uses the O(changed) delta path against the new baseline.
        reset_fingerprint_probe(&db);
        std::fs::write(dir.join("a.md"), "alpha v2 after recovery\n").unwrap();
        let next = reconcile_and_persist_at(
            &wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later + Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert_eq!((next.indexed, next.skipped_unchanged), (1, 1));
        assert_eq!(read_fingerprint_probe(&db), (0, 0, 1));
    }

    // --- #2354: event-driven debouncer & callback-boundary filtering ---

    #[test]
    fn filter_raw_event_drops_access_and_git_internal_events() {
        let wiki_root = Path::new("/tmp/wiki");
        let page = wiki_root.join("ws/proj/page.md");
        let root_git = wiki_root.join(".git/logs/HEAD");
        let nested_git = wiki_root.join("ws/proj/.git/config");

        // Access events (inotify OPEN / READ) must be dropped before the channel.
        for kind in [
            EventKind::Access(notify::event::AccessKind::Open(
                notify::event::AccessMode::Any,
            )),
            EventKind::Access(notify::event::AccessKind::Read),
            EventKind::Any,
        ] {
            let ev = notify::Event::new(kind).add_path(page.clone());
            assert!(
                filter_raw_event(wiki_root, ev).is_none(),
                "non-mutating event {kind:?} must be dropped at callback boundary"
            );
        }

        // Events whose paths are all inside `.git/` must be dropped completely.
        for git_path in [&root_git, &nested_git] {
            let ev = notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
                .add_path(git_path.clone());
            assert!(
                filter_raw_event(wiki_root, ev).is_none(),
                ".git path {} must be dropped at callback boundary",
                git_path.display()
            );
        }

        // Mixed event keeps only non-git paths.
        let mixed = notify::Event::new(EventKind::Modify(notify::event::ModifyKind::Any))
            .add_path(root_git.clone())
            .add_path(page.clone())
            .add_path(nested_git);
        let (kind, paths) = filter_raw_event(wiki_root, mixed).expect("page path must survive");
        assert_eq!(kind, EventKind::Modify(notify::event::ModifyKind::Any));
        assert_eq!(paths, vec![page.clone()]);

        // Actionable Remove and Create pass through.
        let remove = notify::Event::new(EventKind::Remove(notify::event::RemoveKind::File))
            .add_path(page.clone());
        let (kind, paths) = filter_raw_event(wiki_root, remove).expect("remove must pass through");
        assert_eq!(kind, EventKind::Remove(notify::event::RemoveKind::File));
        assert_eq!(paths, vec![page]);
    }

    #[test]
    fn pending_debounce_coalesces_rapid_writes_and_merges_kinds() {
        let mut pending = PendingDebounce::new();
        let t0 = tokio::time::Instant::now();
        let path_a = PathBuf::from("/tmp/wiki/ws/proj/a.md");
        let path_b = PathBuf::from("/tmp/wiki/ws/proj/b.md");

        // Rapid writes to the same path push its deadline forward and coalesce.
        pending.record(
            path_a.clone(),
            EventKind::Create(notify::event::CreateKind::File),
            t0,
        );
        let t1 = t0 + Duration::from_millis(100);
        pending.record(
            path_a.clone(),
            EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Content,
            )),
            t1,
        );
        let t2 = t0 + Duration::from_millis(200);
        pending.record(
            path_a.clone(),
            EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Content,
            )),
            t2,
        );

        // Not ready at original t0 + DEBOUNCE_WINDOW because t2 extended it.
        assert!(pending.drain_ready(t0 + DEBOUNCE_WINDOW).is_empty());
        assert_eq!(pending.next_deadline(), Some(t2 + DEBOUNCE_WINDOW));

        // Ready once DEBOUNCE_WINDOW elapses after the last write: exactly one event.
        let flushed = pending.drain_ready(t2 + DEBOUNCE_WINDOW);
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].0, path_a);
        assert_eq!(
            flushed[0].1,
            EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Content
            ))
        );

        // Create/Modify followed by Remove preserves Remove; Remove followed by Create preserves Create.
        pending.record(
            path_a.clone(),
            EventKind::Modify(notify::event::ModifyKind::Any),
            t0,
        );
        pending.record(
            path_a.clone(),
            EventKind::Remove(notify::event::RemoveKind::File),
            t1,
        );
        pending.record(
            path_b.clone(),
            EventKind::Remove(notify::event::RemoveKind::File),
            t0,
        );
        pending.record(
            path_b.clone(),
            EventKind::Create(notify::event::CreateKind::File),
            t2,
        );

        // path_a flushes at t1 + DEBOUNCE_WINDOW while path_b stays pending until t2 + DEBOUNCE_WINDOW.
        let first = pending.drain_ready(t1 + DEBOUNCE_WINDOW);
        assert_eq!(
            first,
            vec![(path_a, EventKind::Remove(notify::event::RemoveKind::File))]
        );
        assert_eq!(pending.next_deadline(), Some(t2 + DEBOUNCE_WINDOW));

        let second = pending.drain_ready(t2 + DEBOUNCE_WINDOW);
        assert_eq!(
            second,
            vec![(path_b, EventKind::Create(notify::event::CreateKind::File))]
        );
    }

    #[test]
    fn rescheduling_the_earliest_path_leaves_no_stale_deadline() {
        let mut pending = PendingDebounce::new();
        let t0 = tokio::time::Instant::now();
        let t1 = t0 + Duration::from_millis(1);
        let t2 = t0 + Duration::from_millis(2);
        let a = PathBuf::from("a.md");
        let b = PathBuf::from("b.md");
        let modify = EventKind::Modify(notify::event::ModifyKind::Any);
        let remove = EventKind::Remove(notify::event::RemoveKind::File);

        pending.record(a.clone(), modify, t0);
        pending.record(b.clone(), modify, t1);
        assert_eq!(pending.next_deadline(), Some(t0 + DEBOUNCE_WINDOW));
        pending.record(a.clone(), remove, t2);

        assert_eq!(pending.next_deadline(), Some(t1 + DEBOUNCE_WINDOW));
        assert!(pending.drain_ready(t0 + DEBOUNCE_WINDOW).is_empty());
        assert_eq!(pending.drain_ready(t1 + DEBOUNCE_WINDOW), vec![(b, modify)]);
        assert_eq!(pending.next_deadline(), Some(t2 + DEBOUNCE_WINDOW));
        assert_eq!(pending.drain_ready(t2 + DEBOUNCE_WINDOW), vec![(a, remove)]);
        assert!(pending.drain_ready(t2 + DEBOUNCE_WINDOW).is_empty());
        assert_eq!(pending.next_deadline(), None);
    }

    #[test]
    fn paths_with_equal_deadlines_are_each_drained_once() {
        let mut pending = PendingDebounce::new();
        let now = tokio::time::Instant::now();
        let deadline = now + DEBOUNCE_WINDOW;
        let path_a = PathBuf::from("a.md");
        let path_b = PathBuf::from("b.md");
        let modify = EventKind::Modify(notify::event::ModifyKind::Any);
        pending.record(path_a.clone(), modify, now);
        pending.record(path_b.clone(), modify, now);
        pending.record(path_a.clone(), modify, now);

        assert_eq!(pending.next_deadline(), Some(deadline));
        assert!(
            pending
                .drain_ready(deadline - Duration::from_millis(1))
                .is_empty()
        );
        let mut ready = pending.drain_ready(deadline);
        ready.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(ready, vec![(path_a, modify), (path_b, modify)]);
        assert!(pending.drain_ready(deadline).is_empty());
        assert_eq!(pending.next_deadline(), None);
    }

    #[test]
    fn empty_pending_debounce_arms_no_wakeup_timer() {
        let mut pending = PendingDebounce::new();
        assert_eq!(
            pending.next_deadline(),
            None,
            "idle debouncer must not arm any wakeup timer"
        );

        let t0 = tokio::time::Instant::now();
        let path = PathBuf::from("/tmp/wiki/ws/proj/idle.md");
        pending.record(path, EventKind::Modify(notify::event::ModifyKind::Any), t0);
        assert_eq!(pending.next_deadline(), Some(t0 + DEBOUNCE_WINDOW));

        let ready = pending.drain_ready(t0 + DEBOUNCE_WINDOW);
        assert_eq!(ready.len(), 1);
        assert_eq!(
            pending.next_deadline(),
            None,
            "after flushing all pending entries, no wakeup timer may remain armed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn due_debounce_is_flushed_with_an_event_backlog() {
        let (_tmp, _store, wiki, ws, proj) = setup().await;
        let settled = PathBuf::from(ws.to_string())
            .join(proj.to_string())
            .join("removed.md");
        let busy = wiki.root().join(&settled).with_file_name("busy.md");
        let (event_tx, event_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let (_shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let watcher = run_loop(wiki.clone(), event_rx, shutdown_rx);
        tokio::pin!(watcher);

        event_tx
            .try_send((
                EventKind::Remove(notify::event::RemoveKind::File),
                vec![wiki.root().join(&settled)],
            ))
            .unwrap();
        assert!(futures_util::poll!(watcher.as_mut()).is_pending());
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(futures_util::poll!(watcher.as_mut()).is_pending());
        assert_eq!(event_tx.capacity(), EVENT_CHANNEL_CAPACITY);
        assert!(!wiki.git().written_paths().contains(&settled));

        tokio::time::sleep(DEBOUNCE_WINDOW).await;
        for _ in 0..EVENT_CHANNEL_CAPACITY {
            event_tx
                .try_send((
                    EventKind::Modify(notify::event::ModifyKind::Any),
                    vec![busy.clone()],
                ))
                .unwrap();
        }
        assert!(futures_util::poll!(watcher.as_mut()).is_pending());
        assert!(event_tx.capacity() < EVENT_CHANNEL_CAPACITY);
        assert!(
            wiki.git().written_paths().contains(&settled),
            "the settled removal should reach the checkpoint while other events are queued"
        );
    }

    struct InterruptAfterFirstScopeEmbedder {
        calls: std::sync::atomic::AtomicUsize,
        shutdown_tx: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    #[async_trait::async_trait]
    impl ai_memory_llm::Embedder for InterruptAfterFirstScopeEmbedder {
        fn provider(&self) -> &'static str {
            "synthetic"
        }

        fn model(&self) -> &str {
            "interrupt-after-scope-1"
        }

        fn dim(&self) -> u32 {
            16
        }

        async fn embed(&self, _text: &str) -> ai_memory_llm::LlmResult<Vec<f32>> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n >= 2 {
                if let Some(tx) = self
                    .shutdown_tx
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                {
                    let _ = tx.send(());
                }
                std::future::pending::<()>().await;
            }
            Ok(vec![0.25; 16])
        }
    }

    #[tokio::test]
    async fn cold_reconcile_persists_fingerprints_incrementally_across_interrupted_pass() {
        let (tmp, store, wiki, ws, proj_a) = setup().await;
        let proj_b = store
            .writer
            .get_or_create_project(ws, "project-b", None)
            .await
            .unwrap();
        let proj_c = store
            .writer
            .get_or_create_project(ws, "project-c", None)
            .await
            .unwrap();
        let mut projects = [proj_a, proj_b, proj_c];
        projects.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        let [first_scope, second_scope, third_scope] = projects;

        for (idx, proj) in [first_scope, second_scope, third_scope]
            .into_iter()
            .enumerate()
        {
            let dir = proj_dir(&tmp, ws, proj);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("a.md"), format!("scope {idx} alpha\n")).unwrap();
            std::fs::write(dir.join("b.md"), format!("scope {idx} beta\n")).unwrap();
        }

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let interrupting_embedder: std::sync::Arc<dyn ai_memory_llm::Embedder> =
            std::sync::Arc::new(InterruptAfterFirstScopeEmbedder {
                calls: std::sync::atomic::AtomicUsize::new(0),
                shutdown_tx: std::sync::Mutex::new(Some(shutdown_tx)),
            });
        let interrupting_wiki = wiki
            .clone()
            .with_store_reader(store.reader.clone())
            .with_embedder(interrupting_embedder);

        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        let mut streaks = MissingStreaks::new();
        let mut fingerprints = IndexedFingerprints::new();
        let mut persisted =
            seed_fingerprints_from_store(&interrupting_wiki, &mut fingerprints).await;
        assert_eq!(persisted.as_ref().map(HashMap::len), Some(0));

        let mut shutdown = ShutdownSignal::new(shutdown_rx);
        let interrupted = reconcile_and_persist_with_shutdown(
            &interrupting_wiki,
            &mut streaks,
            &mut fingerprints,
            &mut persisted,
            later,
            &mut shutdown,
            true,
        )
        .await
        .unwrap();
        assert!(
            interrupted.cancelled,
            "reconcile pass must stop mid-pass when shutdown triggers during scope 2"
        );
        assert_eq!(interrupted.indexed, 2);

        let persisted_rows = store.reader.load_wiki_file_fingerprints().await.unwrap();
        assert_eq!(
            persisted_rows.len(),
            2,
            "scope 1's fingerprints must be durably persisted in SQLite before scope 2 finishes"
        );
        assert!(
            persisted_rows
                .iter()
                .all(|row| row.workspace_id == ws && row.project_id == first_scope),
            "only completed scope 1's rows should be persisted across the interrupted pass"
        );

        // Simulate restart: seed from SQLite and verify scope 1's pages are skipped
        // while scopes 2 and 3 finish indexing.
        let fast_embedder: std::sync::Arc<dyn ai_memory_llm::Embedder> =
            std::sync::Arc::new(ai_memory_llm::SyntheticEmbedder::new(16));
        let resumed_wiki = wiki
            .with_store_reader(store.reader.clone())
            .with_embedder(fast_embedder);
        let mut restarted_fingerprints = IndexedFingerprints::new();
        let mut restarted_persisted =
            seed_fingerprints_from_store(&resumed_wiki, &mut restarted_fingerprints).await;
        assert_eq!(restarted_fingerprints.len(), 2);

        let resumed = reconcile_and_persist_at(
            &resumed_wiki,
            &mut MissingStreaks::new(),
            &mut restarted_fingerprints,
            &mut restarted_persisted,
            later + Duration::from_secs(60),
        )
        .await
        .unwrap();
        assert_eq!(
            resumed.skipped_unchanged, 2,
            "scope 1's persisted fingerprints must skip reindexing on the resumed pass"
        );
        assert_eq!(
            resumed.indexed, 4,
            "remaining 4 pages across scopes 2 and 3 must index on the resumed pass"
        );
        assert_eq!(
            store
                .reader
                .load_wiki_file_fingerprints()
                .await
                .unwrap()
                .len(),
            6
        );
    }

    struct BlockingReconcileEmbedder {
        entered: std::sync::Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl ai_memory_llm::Embedder for BlockingReconcileEmbedder {
        fn provider(&self) -> &'static str {
            "synthetic"
        }

        fn model(&self) -> &str {
            "blocking-reconcile"
        }

        fn dim(&self) -> u32 {
            16
        }

        async fn embed(&self, _text: &str) -> ai_memory_llm::LlmResult<Vec<f32>> {
            self.entered.notify_waiters();
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(vec![0.25; 16])
        }
    }

    #[tokio::test]
    async fn watcher_stop_halts_in_flight_reconcile_before_reader_pool_closes() {
        let (logs, _guard, _companion) = crate::markdown::log_capture::capture_warns();
        let (tmp, store, wiki, ws, proj_a) = setup().await;
        let proj_b = store
            .writer
            .get_or_create_project(ws, "project-b", None)
            .await
            .unwrap();
        for proj in [proj_a, proj_b] {
            let dir = proj_dir(&tmp, ws, proj);
            std::fs::create_dir_all(&dir).unwrap();
            for idx in 0..4 {
                std::fs::write(dir.join(format!("page-{idx}.md")), format!("body {idx}\n"))
                    .unwrap();
            }
        }

        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let embedder: std::sync::Arc<dyn ai_memory_llm::Embedder> =
            std::sync::Arc::new(BlockingReconcileEmbedder {
                entered: entered.clone(),
            });
        let wiki = wiki
            .with_store_reader(store.reader.clone())
            .with_embedder(embedder);

        let mut handle =
            WatcherHandle::start_with_interval(wiki, Duration::from_millis(20)).unwrap();
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("watcher reconcile should enter in-flight reindex");

        let stop_started = std::time::Instant::now();
        handle.stop().await;
        assert!(
            stop_started.elapsed() < Duration::from_secs(2),
            "WatcherHandle::stop should cancel in-flight reconcile promptly instead of waiting out the embedder"
        );

        store.close().await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        let captured = logs.text();
        assert!(
            !captured.contains("read connection pool is closed"),
            "stopping watcher before store.close() must emit zero ReaderClosed errors; logs:\n{captured}"
        );
        assert!(
            !captured.contains("reconcile reindex failed"),
            "stopping watcher before store.close() must emit zero reconcile failure warnings; logs:\n{captured}"
        );
    }
}
