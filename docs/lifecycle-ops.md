# Lifecycle operations

Reference for the destructive / state-touching ai-memory commands.
Read this before running anything that mutates wiki + db, especially
on a homelab box where mistakes are harder to undo.

## TL;DR - safety matrix

| Command | Safe with server **running**? | Wipes data? | Reversible? | Notes |
|---|---|---|---|---|
| `purge-project --confirm` | ✅ yes | the one project's data, **plus** any observation stamped into a different project by one of this project's sessions (cascades regardless of the observation's own `project_id`), and it nulls (does not delete) the session reference on any handoff in a different project that this project's sessions authored or accepted | no | Deletes the UUID-namespaced wiki root and raw workstream segments. Refuses with `409` while a managed workstream under the project holds a live run lease; `--force` overrides. Logical delete by default; `--compact` additionally rebuilds the FTS indexes and `VACUUM`s (see below). Without `--confirm` it previews the same counts, including the cross-project ones, before refusing (see below). |
| `purge-session --session-id --confirm` | ✅ yes | the one session's data, **plus** any observation stamped into a different project by this session (cascades regardless of the observation's own `project_id`), and it nulls (does not delete) the session reference on any handoff in a different project that this session authored or accepted | no | Deletes one session by UUID: its row, its observations, the handoffs it **authored**, the messages it **sent**, the transcript text and raw segments that managed runs imported for it, its `sessions/<id>.md` page and every superseded version, their embeddings, and its auto-improve runs. A session that a live `ai-memory run` holds is refused with `409`. Strictly scoped: a session that does not belong to the named workspace/project is a `404` and nothing is deleted. Handoffs the session only *accepted* and messages it only *claimed* are kept: that text belongs to the session that wrote it. Logical delete by default; `--compact` additionally rebuilds the FTS indexes and `VACUUM`s (see below). Without `--confirm` it previews the same counts, including the cross-project ones, before refusing (see below). |
| `handoffs --expire-all --confirm` | ✅ yes | no (state change only) | no (but nothing is destroyed) | Marks every **open** handoff in the scope `expired` so it stops being offered to an agent. Rows, summaries and provenance are kept and stay visible in the audit log. Unlike the automatic sweep it does **not** spare manual handoffs or ones from another directory. A leftover backlog is made of exactly those, so honouring the exemptions would clear nothing. `--older-than-days N` keeps recent batons. Owner-scoped: never touches another user's baton. |
| `rename-project --from --to` | ✅ yes | no | yes (rename back) | Updates `projects.name` and re-resolves links naming the old or new project coordinate. The on-disk dir is keyed by `project_id` (UUID), so the rename never moves a file. Refuses reserved scopes (`_global`, `_profile`, `_profile.<user id>`) in both directions. |
| `repair-split --project-id --from-project-id` | ✅ yes | no | partly (rename back; the identity stays moved) | Moves an empty project's repository identity onto the project holding the checkout's sessions and archives the empty one (#1993). Refuses when the empty one has sessions, pages or a live run. |
| `/admin/rename-workspace` | ✅ yes | no | yes (rename back) | Updates `workspaces.name` and re-resolves links naming the old or new workspace name; refreshes `_meta.md` scope manifests and checkpoints the wiki tree. Refuses the `default` workspace. |
| `/admin/delete-workspace` | ✅ yes | the workspace and every child project, **plus** any observation stamped into a different workspace by one of this workspace's sessions (cascades regardless of the observation's own `workspace_id`), and it nulls (does not delete) the session reference on any handoff in a different workspace that this workspace's sessions authored or accepted | no | Runs `purge_workspace` admission first, deletes SQLite rows in one cascade, removes the UUID-keyed workspace directory and managed-workstream raw segments, reports filesystem partial failures, and dispatches mirror notification after durable work. Logical delete by default; `"compact": true` additionally rebuilds the FTS indexes and `VACUUM`s (see below). `"dry_run": true` previews the same counts, including the cross-workspace ones, without deleting anything (see below). |
| `move-project --confirm` | ✅ yes | source only in the merge case (a `Reject`-policy `purge_project` webhook can still abort the source teardown leaving everything intact) | no | Fresh destination → lossless **true move** (re-stamp `workspace_id`, keep `project_id`, rename the dir): sessions/observations/handoffs + history all survive. Destination with a same-named project → **copy+purge merge**: only latest pages migrate.  An existing same-named destination project makes this a **copy+purge merge**, which deletes the source's sessions, observations, handoffs and older page versions: it now needs `--allow-lossy-merge` as well, and without it the server answers `409` naming the counts it would discard (#1713). |
| `merge-project [--confirm]` | ✅ yes | no | no | Same-workspace, lossless identity repair. The default is a writer-transaction dry run. `--confirm` re-stamps every history-bearing row and removes the source only after the target files are installed; open sessions and live managed runs refuse. Same-path bodies are appended into a new stale-flagged target version while both histories remain reachable. |
| `move-session <id> --to --confirm` | ✅ yes | no | yes (move it back) | Re-stamps one session (or every session touching `--from-project`) into another project: `sessions`, `observations`, its `handoffs`, consolidation jobs and map-reduce checkpoints, auto-improve runs/claims, profile prompt candidates, ingest keys, its `retrieval_history` rows and its `sessions/<id>.md` page (along with its page feedback, query signals, entity links, and resolved page links under `--pages move`), one transaction per session; the page file moves with it (`--pages move`, default) or is retired for regeneration. Without `--confirm` it is a real dry run (rolled back). Refuses with `409` an open session or a pending consolidation job unless `--force`. |
| [`consolidate-backfill`](#consolidate-backfill) | ✅ yes | queues confirmed session IDs | no | Preview is read-only. Confirmed work can send session data to the configured LLM. |
| `backfill-session-summaries --ended-before-days N [--confirm]` | ✅ yes | writes rule-based `sessions/<id>.md` pages, their session summary pointers and observation watermarks | no (a later consolidation or end replaces the pointer; raw capture stays until the forget sweep) | Preview by default: a bounded, read-only selection. Only `--confirm` writes, one per-session CAS; sessions whose capture, page or eligibility changed after selection are skipped. Root-only in multi-user mode. |
| `repair-backfill-timestamps --project --confirm` | ✅ yes | no | yes, if the operator kept the audit row or the CLI's before/after report (nothing else) | Corrects `sessions.started_at`/`ended_at` for sessions an older `backfill` imported before it carried the transcript's own event time. The CLI reads the operator's local transcripts read-only and posts candidate `(session_id, started_at, ended_at)` tuples to `POST /admin/repair-session-times`, which validates each one against `(workspace, project)` (a candidate outside that scope is `not_found` and untouched), only rewrites a row whose `started_at` postdates the candidate's own end (`not_flattened` otherwise, so a correctly hook-captured session or a re-run is a no-op), refuses negative/inverted/future-dated times, and never assigns an end time to a session still open. Without `--confirm` the server validates and reports inside a rolled-back transaction, so it is a real dry run; a confirmed run writes one `audit_log` row per request with the before/after times. Touches only the two timestamp columns of rows already in scope; `observations` and pages (including the session's own page frontmatter) are untouched. |
| `backup --to` | ✅ yes | no | n/a | Streams a gzipped tarball of the SQLite snapshot and wiki tree. The database stays writable, but hooks can wait for ledger appends during staging. |
| [`forget-sweep` raw observation pass](#backfill-session-summaries) | ✅ yes | old observations from sessions with a live summary in this project | only from a prior backup | Off by default. `--dry-run` reports `observations_prunable`. |
| `forget-sweep` event-ledger pass (`[decay] ledger_retention_months`) | ✅ yes | old hook event ledger *files* (`log-YYYY-MM.md`) from disk, nothing in the database | no ai-memory command restores a ledger (`restore-page` restores pages only); the content stays in the wiki's git history when a checkpoint captured it, recoverable with plain git until the repository is compacted | **Off by default** (`0`). Runs inside the forget sweep, so `--dry-run` previews it: the report lists `ledgers_prunable` and `ledger_bytes_prunable`. Online through the admin API. Only a file whose name is `log-YYYY-MM.md` **and** whose content opens with a ledger hook entry qualifies; `log.md`, the current month and the previous month are never deleted, whatever the setting. Each removal consults the blocking admission chain (`delete_event_ledger` op); a `reject`-policy webhook keeps the file and the report counts it in `ledgers_undeleted`. |
| `forget-sweep` token-call tool pass (`[decay] token_call_tool_retention_days`) | ✅ yes | tool reference rows (`token_call_tools`) of old calls in closed sessions; `token_calls` and `session_usage` totals stay intact | no | **Off by default** (`0`). Runs inside the forget sweep, so `--dry-run` previews it: the report lists `token_call_tools_prunable`. Prunes only closed sessions in the selected workspace/project in bounded `observation_prune_batch` transactions. |
| `reclaim-ledger-versions` | ✅ yes | superseded pre-#660 ledger page *versions* only | no (the latest page version stays) | Dry-run by default; needs `--confirm` to delete. Online through the writer actor, safe alongside the live writer. Content-gated: only non-latest, non-decay `log.md`/`log-YYYY-MM.md` versions whose body opens with a ledger hook entry are removed; a real page that merely shares the name is untouched. `--compact` additionally rebuilds FTS and `VACUUM`s to reclaim the freed bytes. |
| `redact --rescrub [--confirm] [--compact] [--value-stdin]` / `POST /admin/redact` | ✅ yes | no rows or pages are deleted (matching entities and profile candidates excepted); credential text the current sanitizer, or one piped value, matches is replaced by `[REDACTED:<kind>]` in every stored text column, every page version, hook ledgers and proposal sidecars | no | Preview by default; `--confirm` writes. Raw history and page history are rewritten in place in writer batches; live pages get a new version through the wiki and one git checkpoint. Git history and managed-run segments are scanned, not rewritten; exit 3 while a copy may remain. Root-only on a multi-user server; `--value-stdin` root-only always. See [`redact`](#redact). |
| `compact --confirm` / `POST /admin/compact` | ✅ yes | no (reclaims free SQLite pages only) | n/a | Rebuilds FTS5 indexes, runs `VACUUM` under an exclusive writer lock, and checkpoints `-wal`. `POST /admin/compact` accepts `"background": true` (`202` with a single-slot job polled via `GET /admin/compact`: `idle`, `running`, `succeeded`, `failed`). Root-only in multi-user mode. |
| `delete-page --path <P> [--dry-run]` | ✅ yes | one current markdown page and its SQLite versions | yes (via `restore-page` / `memory_restore_page`) | Deletes one page through `POST /admin/delete-page`. `--dry-run` validates the path and resolves `(workspace, project)` locally, printing what would be deleted without contacting the server. |
| `checkpoints` | ✅ yes | no | n/a | Lists recent wiki git checkpoints. Read-only. |
| `restore-page --path (--from REV \| --page-id UUID)` | ✅ yes | overwrites one markdown page version | yes (restore another retained version) | Restores one page from wiki git history or a retained SQLite page version, reindexes it, and writes a post-restore checkpoint. `--page-id` reaches source history preserved by `merge-project`; it does not restore other DB state. |
| MCP `memory_restore_page` | ✅ yes | no (writes a new current version; the replaced one stays reachable) | yes (restore another checkpoint) | Lists a page's checkpoints, or writes one back through the `memory_write_page` path. Admin only, like `restore-page`. See [below](#mcp-memory_restore_page). |
| `backup-agents --to` / `restore-agents --from <tarball>` | ✅ yes (client-side; never touches the server or its data dir) | no | yes (`restore-agents --apply` keeps timestamped copies of overwritten files) | Agent-config assets, not wiki/db: MCP configs (redacted unless `--include-secrets`), hook configs, instructions, skills, plugins. `backup-agents` enforces the restore limits before replacing an existing archive. Use `--agents` or `--scope` to split a selection that exceeds them. `restore-agents` is a dry run by default; `--apply` writes to disk and `--force` overwrites existing or differing targets. Non-MCP assets are restored verbatim and may contain secrets, so only `--apply` an archive whose source you trust. |
| `restore --from <tarball> [--pre-migration-package]` | ❌ **stop the server first** | overwrites the data dir | no (without prior backup) | Refuses if any sibling `ai-memory` process is alive (sysinfo guard). Stages and verifies the archive before swapping it in, so a failed restore leaves `wiki/` and `db/` as they were (`--pre-migration-package` accepts a boot-time full data-dir pre-migration snapshot, extracting `wiki/`, `db/memory.sqlite`, `db/memory.sqlite-wal`, and `config.toml` while skipping non-data entries). Keeps an existing `config.toml` and saves the backup's as `config.toml.from-backup` unless `--with-config` is passed. From the wiki's `.git` it restores only git's data (objects, refs, logs, HEAD, the index) and writes a fresh git config; hooks, the archived config and anything else git would run or follow are left out and listed, as is any file named `HEAD` elsewhere in the wiki, so a restored folder cannot act as a repository of its own. The staged snapshot is opened with the **current** binary, so its pending migrations run before the swap: this is not a version rollback, and the boot does not guarantee a backup before migrating — before any upgrade, run `ai-memory backup` with the binary that is live, and to roll back use the older binary's (or image's) `restore`. |
| `reset --confirm` | ❌ **stop the server first** | yes, all data | no | Refuses if any sibling `ai-memory` process is alive (sysinfo guard). |
| `reindex` | ❌ **stop the server first** | no wiki wipe; requires a clean DB | only with prior DB backup | Rebuilds pages/links/FTS from `wiki/` using `_meta.md` manifests. Refuses if SQLite already has rows so stale DB-only state cannot survive silently. |

`purge-project`, `rename-project` and `move-project` also take `--project-id
<uuid>` instead of the name (`project_id` on the admin endpoints), for a project
whose name is ambiguous: an empty legacy twin row left by an older migration
can carry another project's old name, and the name lookup refuses it.
`list-projects` prints each project's id. The id is looked up inside the
workspace the command names. On the admin endpoints, sending both the name and
the id, or neither, is a `400`, so is a malformed UUID, and an id that names no
project in that workspace is a `404`. The CLI refuses both flags together before
sending anything, and with neither it resolves the project the way other
commands do: the `.ai-memory.toml` marker's `project`, then the git remote, then
the directory name. `--confirm`, the preview and every other guard behave the
same as with a name.

That derived target is a deprecation, not a promise: `purge-project --confirm`
without `--project`/`--project-id` prints the project it resolved and the
command that names it, and it will be refused in 4.0, because the one thing a
purge must not do is guess between "the checkout I am standing in" and "the
project I meant" (#1642). An explicitly empty flag is already refused: `--project
""` used to pass the "was it named" check and then resolve as if it had not been
passed, which is how an unset variable in a script reached a real delete.

After a successful `purge-project --confirm`, the CLI removes this client's
bindings to the purged project ID and their matching checkout links. A later
`ai-memory run` in that checkout can resolve the project by name again.
Previews and failed purges leave the registry unchanged. Older servers omit
`project_id` from the report, so the CLI only clears bindings with those
servers if you supplied `--project-id`.

State-touching commands route through the HTTP admin API except `reset`,
`restore`, and `reindex`, which are direct-disk lifecycle operations that
fundamentally cannot run while another process holds the SQLite WAL writer. See
[AGENTS.md, invariant 9](../AGENTS.md#cross-cutting-invariants-do-not-violate)
for the live-process guard.


## What "deleted" means (`purge-session`, `purge-project`, `delete-workspace`)

`purge-session` answers *"forget this conversation"*: after it runs, the
session is gone from the API, from `status` counts and from search.
It removes both earlier and later summary versions identified as belonging to
that session; hand-written versions at the same path remain, including a later
live wiki file. The session's query text goes too: its query signals and opt-in
retrieval history are filed under the project it queried, so the purge deletes
them in every project. `purge-project` and `delete-workspace` do the same for
their sessions.

Two more copies of the conversation go with it (#3279):

- **Messages the session sent** are deleted in any state, including one that a
  recipient project has not read yet. A message it only claimed stays.
- **The transcript that [`ai-memory run`](managed-workstreams.md) imported**
  is cleared. Its events are matched on the session id derived from the
  harness's native id, plus the harness, the operator and the project. An
  administrator's purge also takes runs that record no operator. The event
  rows stay, empty, because deleting the newest ones would reuse sequence
  numbers that another harness has already read past. The raw segment files
  under `raw/workstreams/` that hold only this session are deleted. One that
  cannot be read or removed is listed in `transcript_segments_failed`.
  Events of the session that another project imported, or a run this purge may
  not reach, keep their text and are counted in `transcript_events_skipped`.
  `ai-memory redact` can still remove a credential from them.

A later sync of the purged session stores nothing. While a managed run with an
unexpired lease holds the session, the purge and its preview answer `409`:
end the run first.

```bash
ai-memory purge-session \
  --workspace default --project my-app \
  --session-id 0199f3d2-1c4e-7a10-9f3b-2b0c5d8e7a11 \
  --confirm
```

It is a **logical delete**, and the distinction matters if you are answering a
regulatory erasure request rather than tidying up:

| | default | `--compact` |
|---|---|---|
| Reachable through the API / MCP tools | no | no |
| Returned by search (FTS) | no | no |
| Live wiki Markdown file | no, best-effort | no, best-effort |
| Bytes still present in `memory.sqlite` | **yes**, in free pages | no |
| Text still in the wiki git history | **yes** | **yes** |
| Present in backups taken before the purge | **yes** | **yes** |
| Cost | one transaction | rewrites the whole database |

`--compact` rebuilds the affected FTS5 indexes and then `VACUUM`s to release the freed
pages. The rebuild is needed because an ordinary delete leaves the tokens inside
the index segments, and a `VACUUM` alone does not clear them. It needs free disk space of roughly the database's own size and takes
minutes on a large store, which is why it is opt-in.

`VACUUM` rewrites every page through the SQLite write-ahead log, so the `-wal`
file next to `memory.sqlite` grows to roughly the database's size while it runs.
`compact`, `reclaim-ledger-versions --compact` and the purges with `--compact`
therefore run `PRAGMA wal_checkpoint(TRUNCATE)` right after the `VACUUM`, and the
`-wal` goes back to zero bytes (`POST /admin/compact` also accepts
`"background": true` to run compaction asynchronously on a single-slot background
task and report progress at `GET /admin/compact`). If a reader holds an old snapshot the checkpoint
cannot finish: the command still succeeds, `ai-memory` logs a `warn` with the
`busy`, `log` and `checkpointed` counts, and the `-wal` keeps its size until a
later checkpoint after that reader is gone (the writer waits up to 5 seconds for
readers before giving up). The writer connection also sets `journal_size_limit`
to 64 MiB, which is the size the `-wal` is cut back to after any checkpoint. It
is not a cap: a running transaction, or a reader that blocks the checkpoint, can
push the file past it. On `SIGINT`, `SIGTERM`, Ctrl-C or the end of stdio input, `serve` closes its read
connections and runs one last checkpoint, waiting at most 5 seconds for it; a
read still running keeps its connection until it ends, and the checkpoint is
best effort. A `SIGKILL` leaves the `-wal` as it was and the next start replays
it.

**`--compact` is not forensic erasure.** The wiki git repository stores page
content in its objects *and its commit messages*, and any backup taken before
the purge still contains everything. Removing the bytes from the live SQLite
file is worth doing on its own terms; do not describe it to a user as a
guarantee that the content is unrecoverable, because it is not.

### Preview without `--confirm`

Without `--confirm`, the CLI first asks the server for a preview
(`"dry_run": true` in the request, exactly like `purge-project`'s own field).
`dry_run` always wins over `confirm` (`{"confirm": true, "dry_run": true}`
still only previews), so a preview request can never become destructive by
accident.

The preview runs the same lookups and counts a confirmed purge uses to decide
what to delete, with the same 404 for a session outside the named scope, including
two cross-project counts for what purging this *session* collaterally
deletes or orphans in a *different* project through its own id
(`collateral_observations_deleted`, `collateral_handoffs_denulled`, the same shape `purge-project`'s preview reports one level up, at project rather than
session granularity), without ever issuing the `DELETE`. It never runs the
delete and rolls it back. Because nothing is deleted, `removed_paths` in the
reply names the wiki page paths a confirmed purge *would* remove (not paths already gone), and `files_deleted`/`files_failed` are always empty, since no
file is touched; neither the `purged_sessions` tombstone nor the `audit_log`
row is written, and neither checkpoint is taken. The reply carries
`"dry_run": true`. The CLI prints:

```
Would purge session from default/my-app: 1063 observations, 0 handoffs, 1 pages, 0 auto-improve runs.
```

(followed by "Plus N messages it sent." and "Plus the text of N transcript
events and N transcript files." when there are any, by "N transcript events keep
their text" when some are out of its reach, and with a trailing "Plus N observations in other projects via this session" /
"Plus N handoffs ..." clause when either cross-project count is non-zero;
note the session id itself is never printed: the caller already has it, and
this command exists to make a session stop existing), then still refuses with
the existing "destructive and irreversible" message and a non-zero exit. The preview adds information to the refusal and never
substitutes for `--confirm`.

A preview also skips the blocking admission call a confirmed purge makes
before deleting anything (`admit_purge_session`): nothing was decided yet, so
there is nothing for a `Reject`-policy webhook to act on. This means a `200`
preview is not a guarantee: that same webhook only runs on the confirmed
path and can still refuse the real purge afterward.

If the server is unreachable, times out (a few seconds, auth-token refresh
included), or predates this field (a plain `400`), the CLI falls back
silently to the plain refusal with no preview line. A `404`/`403` (or any
other unexpected status) prints the server's own error before the refusal
instead, since the operator asked what would happen and the server has a
real answer.

The preview asks the server the confirmed purge will use. In a checkout whose
`.ai-memory.toml` selects a server profile (`server = "<name>"`, see
[marker-file.md](marker-file.md)), both go to that profile's URL with its
stored token, never to the install's server with the config bearer. A profile
that does not resolve fails the command before anything is sent, the same way
the confirmed purge fails, and `AI_MEMORY_SERVER_URL` still picks the server
for one command.

A handoff this session only *accepted* (did not author) keeps its row and
its text either way, confirmed or previewed, and loses only its
`accepted_by_session` pointer (`ON DELETE SET NULL`) once the session row is
actually gone; it is never counted in `handoffs_deleted`. The same goes for a
message it only *claimed*, which loses `claimed_by_session`. Another project's
`auto_improve_runs.session_id` is neither counted nor previewed today, as a
known follow-up: it is `ON DELETE SET NULL` and out of scope for this
preview's two `collateral_*` fields, which only cover observations and
handoffs: the same set `purge-project`'s own preview covers, one level up.

### The same is true of `purge-project` and `delete-workspace`

Every row above applies unchanged to `ai-memory purge-project --compact` and to
`POST /admin/delete-workspace` with `{"compact": true}`. The table is a
property of *any* SQLite delete, not of one command: rows go, bytes stay in
free pages until the file is rewritten.

The help text for those two commands used to promise "ALL its data", which read as byte-level removal they never
performed (#540). Both now describe the same boundary and both accept the same
opt-in.

One extra detail applies at project and workspace scope. A managed
workstream's `workstream_events` rows leave through the
`projects → workstreams → workstream_events` cascade rather than through a
`DELETE` against that table, and a cascade does not fire the `AFTER DELETE`
trigger that would drop the row from `workstream_events_fts`. Compaction
therefore rebuilds all three FTS indexes (`pages_fts`,
`observations_fts` and `workstream_events_fts`), not just the two a session
purge needs. Rebuilding only the indexes a given caller "should" have touched
is what leaves a managed agent's transcript text in the file after an operator
asked for it to be reclaimed.

Session purges hold the wiki mutation guard across the database deletion and
file cleanup. In-flight page writes and watcher reindexes finish before the
purge starts; new ones wait until cleanup completes. This also serializes the
purge with wiki project/session moves. Admission webhooks run before this guard.
File cleanup failures still leave the database purge committed and are reported
in `files_failed`; this coordination does not provide crash-atomic rollback.

The guard is taken before the purge is submitted to the writer actor, so it also
covers the wait for whatever that single queue is already draining, and, with
`compact: true`, the `VACUUM` that runs after the delete commits. A purge on a
busy server therefore holds up wiki mutations for longer than the delete itself.
The git checkpoints taken before and after the purge sit outside the guard: they
bracket it, they do not snapshot it.

Reindex checks session-purge tombstones in the same SQL transaction as its
page write. A watcher event or directory walk that started before a purge
cannot use a stale check to restore a summary left by failed file cleanup.
A manual replacement already preserved by the purge remains reindexable:
the disk page must not name the purged session as its owner, and a live
non-owned version must still exist at that path. A leftover legacy summary
without `session_id` has no such surviving version and stays excluded.
The watcher, its reconciliation pass and `reindex` use the same check.

### Scope containment

The session id is never authority on its own. Every statement is filtered on
`workspace_id` and `project_id` as well as `session_id`, the session must
belong to the named scope or the call is a `404` with nothing deleted, and the
derived pages are deleted by **id** rather than by path, because two projects can hold the same `sessions/<uuid>.md`, and deleting by path would take the other
one with it. `/admin/purge-session` runs the admission chain before any row is
touched, so a `failure_policy = reject` webhook can still abort the whole
operation while the data is intact. After the SQL transaction commits, the
server removes only the returned page paths under that same UUID-keyed project
root; the response keeps `removed_paths` for the logical DB purge and reports
actual cleanup in `files_deleted` / `files_failed`. If filesystem removal fails,
the DB purge is not rolled back, the call still returns 200 with `files_failed`
populated, and async `purge_session` observers receive `partial_failure: true`.


## What "project isolation" means here

Every project's data lives under an isolated, UUID-keyed root on disk:

```
<wiki_root>/
├── .git/
├── <workspace_id>/
│   ├── _meta.md                 # workspace name for rebuilds
│   └── <project_id>/
│       ├── concepts/
│       ├── decisions/
│       ├── gotchas/
│       ├── sessions/
│       ├── _rules/
│       ├── _meta.md             # project name, path, optional identity keys (reserved: not a page path)
│       ├── log-YYYY-MM.md      # rolling event log, one file per month
│       └── bootstrap.md
└── <other_workspace_id>/
    └── <other_project_id>/
        └── ...
```

The mutable **project name** (the human-readable `distrobox-gaming`
or `.config` you see in `/web/`) never appears in any disk path; the
stable **project_id UUID** does. SQLite's `projects.name` column maps
name → id. Two projects can have the exact same `pages.path` (e.g.
both have `decisions/0001.md`) without colliding on disk; the
namespaced layout guarantees structural isolation.

The git history is rooted at `<wiki_root>` (one repo, all projects
as subtrees). A `git log` from inside the wiki dir shows changes
across every project; per-project diffs are also possible via
`git log -- <workspace_id>/<project_id>/`.

Each workspace directory also carries `<workspace_id>/_meta.md`, and each
project directory carries `<workspace_id>/<project_id>/_meta.md`. Those small
frontmatter-only manifests store human names (plus `repo_path` for projects),
so a clean SQLite DB can be rebuilt from the UUID-keyed wiki tree alone.

## Command-by-command

### `purge-project`

```bash
ai-memory purge-project --workspace default --project my-project --confirm

# …and to reclaim the freed bytes as well (slow; rewrites the whole database):
ai-memory purge-project --workspace default --project my-project --confirm --compact
```

Like `purge-session`, this is a logical delete unless `--compact` is given;
see [What "deleted" means](#what-deleted-means-purge-session-purge-project-delete-workspace).

What happens, in order:

1. Server looks up `(workspace_id, project_id)` by name. Returns 404
   if either is missing.
2. Refuses with 409 when a managed workstream under the project still
   holds a **live** run lease (`managed_runs.state = 'active'` AND
   `lease_expires_at` in the future). `workstreams` cascades out of
   `projects` and `managed_runs` cascades out of `workstreams`, so
   purging would delete a running agent's lease row: its heartbeat
   would then fail with `409 managed run lease is not active` for the
   rest of the session and the transcript would never reach the ledger.
   A lapsed lease (crashed wrapper) does **not** block the purge.
   `--force` purges anyway.
3. Counts rows that will cascade (`pages`, `sessions`,
   `observations`, `handoffs`, `page_embeddings`, plus `workstreams`
   and `managed_runs`).
4. Single `DELETE FROM projects WHERE id = ?`: the V01 + V05
   `ON DELETE CASCADE` foreign keys propagate to every dependent
   table in one transaction.
5. Best-effort filesystem cleanup removes both the UUID-namespaced wiki root
   and every `<data_dir>/raw/workstreams/<workstream_id>/` segment directory.
6. Returns a summary: `{label, pages_deleted, sessions_deleted, …,
   workstreams_deleted, managed_runs_deleted, workstream_ids,
   files_deleted: [<project_root>, <raw_workstream_dir>, ...],
   files_failed: [...]}`.

`workstream_ids` remains in the report for auditability. Each corresponding
raw segment directory is removed on the server and appears in
`files_deleted`; a failed removal appears in `files_failed` alongside wiki
cleanup failures.

#### Preview without `--confirm`

Without `--confirm`, the CLI first asks the server for a preview
(`"dry_run": true` in the request). `dry_run` always wins over `confirm`:
`{"confirm": true, "dry_run": true}` still only previews, the same way
`reclaim-ledger-versions` treats its own `dry_run` field, so a preview
request can never become destructive by accident.

The preview runs the same lookups and counts steps 1-3 above use to decide
what a confirmed purge would delete (same 404 on an unknown scope, same
`409` on a live managed-run lease without `--force`) and returns those
counts, including the two cross-project ones (an observation deleted, or a
handoff's session reference nulled, in a project other than the one named;
see the matrix row above), without ever issuing the `DELETE` in step 4. It
does not run the delete and roll it back: on a large project that would cost
as much writer-actor time as a real purge (every hook capture queued behind
it pays for that), for no benefit over just counting. Because step 4 never
runs, step 5's filesystem cleanup never runs either (`files_deleted` /
`files_failed` are always empty), and neither the `purged_scopes` tombstone
nor the `audit_log` row from step 4's transaction is written; neither
checkpoint is taken. The reply carries `"dry_run": true`. The CLI prints:

```
Would purge default/my-project: 3 pages, 1 sessions, 1063 observations, 0 handoffs, 3 embeddings, 0 workstreams, 0 managed runs.
```

(with a trailing "Plus N observations in other projects via their sessions"
/ "Plus N handoffs ..." clause when either cross-project count is non-zero),
then still refuses with the existing "destructive and irreversible" message
and a non-zero exit. The preview adds information to the refusal and never
substitutes for `--confirm`.

A preview also skips the blocking admission call a confirmed purge makes
before deleting anything (`admit_purge_project`): nothing was decided yet,
so there is nothing for a `Reject`-policy or scope-guard webhook to act on.
This means a `200` preview is not a guarantee: that same webhook only runs
on the confirmed path and can still refuse the real purge afterward.

If the server is unreachable, times out (a few seconds, auth-token refresh
included), or predates this field (a plain `400`), the CLI falls back
silently to the plain refusal with no preview line, so no existing script's
exit code or error shape changes; only a confirmed purge is ever
destructive. A `404`/`409`/`403` (or any other unexpected status) prints the
server's own error before the refusal instead, since the operator asked what
would happen and the server has a real answer.

Failure modes:

- **Workspace or project name not found** → 404, no mutation.
- **Confirmation flag omitted** → 400, no mutation.
- **Live managed run, no `--force`** → 409 naming the workstreams, no
   mutation. Finish or cancel the session, or re-run with `--force`
   (the running agent then stops being able to save its history).
- **`remove_dir_all` partial failure** (e.g. permissions) → DB
   rows are already gone but `files_failed` is populated. Re-run
   the command with the same args is idempotent; the second call
   returns 404 (project already deleted).

Why this is safe with the server running:

- The DB cascade is one transaction; the writer actor serialises
  it against any other writes.
- The on-disk delete touches only the project's UUID-keyed subdir,
  which no other project shares files with. No race with the
  watcher even mid-write: at worst the watcher emits delete
  events for files we just removed, which it ignores (no DB row
  to reindex).

### `rename-project`

```bash
ai-memory rename-project --workspace default --from old-name --to new-name
```

What happens:

1. Look up `(workspace_id, project_id)` by current name. 404 on
   miss.
2. Validate the new name: non-empty, no `/`, no leading/trailing
   whitespace. Neither the current nor the new name may be a reserved
   scope (`_global`, `_profile`, `_profile.<user id>`). 422 on bad input.
3. `UPDATE projects SET name = ? WHERE id = ?`. UNIQUE-violation on
   the `(workspace_id, name)` index → 422 with "name taken".
   In the same transaction, re-resolve links that name the old or new project
   coordinate. Links written with the old name lose their target, and any
   links already written with the new name resolve if the target page exists.
4. Refresh the UUID-keyed project's `_meta.md` and checkpoint the wiki.
5. Return `{workspace, from, to, pages, checkpoint}` plus
   `manifest_warning` when the post-commit refresh failed.

Zero files move on disk because the disk path is keyed by
`project_id`, not name. The web UI URL `/web/w/<ws>/<proj-name>/…`
just resolves to the same `project_id` after the column update.
This command also does not rename a source checkout or rewrite any native agent
session locator. See [managed workstream rename
behavior](managed-workstreams.md#project-and-directory-renames) before
physically renaming a checkout that has native sessions.
After a successful CLI rename, the client also rekeys its local `show` checkout
link and points this client's saved project bindings at the new name. A
checkout renamed before this release recovers after one `ai-memory run` in it.
A direct `/admin/rename-project` request cannot update other machines'
client registries; the next successful managed `run` from a checkout refreshes
its link.

Reserved scopes (`_global`, `_profile`, `_profile.<user id>`) cannot be
renamed away or used as a destination (`422`): lookups find them strictly
by name, and `default/_global` is read-open by construction even when a
project row carries `access_mode = 'restricted'`. Renaming `_global` away
would strand global preferences, and renaming a restricted project onto it
would make its pages readable by everyone (#3017).

Failure modes:

- **`to` name already exists in this workspace** → 422.
- **`to` invalid (empty, slash, whitespace), or `from` or `to` a reserved `_global` / `_profile*` scope** → 422.
- **Source `from` not found** → 404.
- **Manifest refresh/checkpoint failed after commit** → 200 with
  `manifest_warning`; the SQL rename remains committed and startup manifest
  backfill can repair the disk metadata. The bootstrap, write-page,
  move-project merge, `merge-project`, move-session create, and managed-run responses surface
  the same warning shape when their scope resolution performed the promotion.
  The warning is retained if the promoted operation later fails: MCP puts it at
  `error.data.manifest_warning`, while HTTP admin/managed-run errors keep the
  top-level `manifest_warning`. Their CLI commands print it to stderr; API
  callers receive it in JSON.

### `/admin/rename-workspace`

Renames a workspace by updating `workspaces.name`; on-disk paths remain keyed by
`workspace_id`, so no page files move. After the SQLite rename, the handler
refreshes `_meta.md` scope manifests with `Wiki::backfill_scope_manifests()` and
returns `manifests_refreshed` plus a post-rename checkpoint when the wiki tree
changed.

The `default` workspace cannot be renamed: the request answers `422`. Hook
capture for a checkout without a workspace in its marker, the global
preferences scope and the profiles all find that workspace by name, so a
renamed `default` would leave them in the renamed workspace while the next
capture recreated an empty `default` (#2811). Renaming another workspace to
`default` still works when no workspace holds that name.

The same transaction re-resolves every link that names the workspace under its
old or its new name, so the live link graph matches a clean reindex of the
unchanged wiki (#2731). A `[[<old>/<project>:path]]` link goes unresolved,
since no workspace carries that name any more, and a
`[[<new>/<project>:path]]` link written before the rename reaches its page. A
`[[_global:path]]` link names the `default` workspace, so it follows the same
rule when a workspace is renamed to `default`. Bare links and the other
project-only links resolve through the linking page's own workspace and do not
change.

If manifest refresh fails after the SQLite rename has committed, the rename
still returns `200 OK` with `manifests_refreshed: 0` and a `manifest_warning`
string instead of reporting a misleading 500. The DB rename is authoritative at
that point; operators can rerun a manifest refresh or restore from the emitted
checkpoint if they need to repair `_meta.md` drift.

Failure modes:

- **Source `from` not found** → 404.
- **Source `from` is `default`** → 422.
- **`to` name already exists or is invalid** → 422.
- **Manifest refresh failed after commit** → 200 with `manifest_warning` and
  committed DB rename.

### `/admin/delete-workspace`

Deletes a workspace row and all child projects/pages/sessions/managed
workstreams through the `workspace_id` cascade. The route is guarded by
`force: true` for non-empty workspaces and follows the destructive-operation
ordering used by project purges. It accepts the same opt-in reclaim as the
other two destructive commands (`{"compact": true}`) and is otherwise a
logical delete; see
[What "deleted" means](#what-deleted-means-purge-session-purge-project-delete-workspace).

1. Look up the workspace without creating missing scopes.
2. Run blocking `op=purge_workspace` admission. A reject-policy webhook aborts
   before DB rows or files are removed.
3. Take a pre-delete checkpoint if the wiki tree is dirty.
4. Delete the workspace in one writer-actor transaction, counting
   `projects_deleted`, `pages_deleted`, `sessions_deleted`,
   `observations_deleted`, `handoffs_deleted`, `embeddings_deleted`,
   `workstreams_deleted`, `managed_runs_deleted`, plus the two cross-workspace
   counts (`collateral_observations_deleted`, `collateral_handoffs_denulled`, the same shape `purge-project`'s preview reports one level down, at
   project rather than workspace granularity) before issuing the `DELETE`.
5. Remove `<wiki_root>/<workspace_id>` and every affected
   `<data_dir>/raw/workstreams/<workstream_id>` directory from disk. The
   response reports `workstreams_deleted`, `managed_runs_deleted`, and the
   cleaned `workstream_ids` alongside the filesystem results.
6. Dispatch non-blocking `purge_workspace` mirror notifications after durable
   work. If the DB delete committed but disk removal failed, the response
   includes `files_failed` and webhook `ctx.partial_failure: true`.
7. Take a post-delete checkpoint if the wiki tree changed.

Failure modes:

- **Workspace not found** → 404, no mutation.
- **Non-empty workspace without `force: true`** → 409, no mutation.
- **Reject-policy `purge_workspace` webhook fails** → 500, no DB/disk mutation.
- **Filesystem removal fails after SQL commit** → 200 with `files_failed`
  populated and `partial_failure: true` on async mirror notifications; manual
  cleanup of the reported path is required.

#### Preview with `"dry_run": true`

`"dry_run": true` in the request body always wins (`{"force": true,
"dry_run": true}` still only previews), so a preview request can never
become destructive by accident, the same pattern `purge-project` uses for
its own `dry_run` field. The preview runs step 4's
counts (including the two cross-workspace ones) against the same rows a
confirmed delete would remove, using the same `409` for a non-empty
workspace without `force` and the same `404` for an unknown workspace, and
returns before ever issuing the `DELETE`. Steps 2, 3, 5, 6, and 7 never run
under `dry_run`: no admission call, no wiki directory removal, no mirror
dispatch, no checkpoint; `files_deleted`/`files_failed` are always empty and
`pre_checkpoint`/`checkpoint` are always absent. The reply carries
`"dry_run": true`. There is no CLI subcommand for `delete-workspace` today,
so this preview is HTTP-only.

The two `collateral_*` fields cover only observations and handoffs, the same
set `purge-project`'s own preview covers. `agent_messages` (V64, the
cross-workspace mailbox) is affected the same cross-workspace way and is
neither counted nor previewed today, as a known follow-up: a message TO a
*different* workspace's mailbox is deleted outright if it was sent FROM the
workspace being deleted (`from_workspace_id` is `ON DELETE CASCADE`, with no
regard for the message's own `to_workspace_id`), and `from_session_id`/
`claimed_by_session` pointers on messages elsewhere are nulled, not deleted,
when they reference a session that lived in the deleted workspace (`ON DELETE
SET NULL`).

### `merge-project`

Use this only when two project rows in one workspace are the same logical
working copy, often after `audit-contamination` reports a case/accent spelling
collision:

```bash
# Exact dry run: no files or rows change.
ai-memory merge-project --workspace default --from Renato --into renato

# Apply after inspecting the counts.
ai-memory merge-project --workspace default --from Renato --into renato --confirm
```

The command is root-only on a multi-user server, like every `/admin/*`
operation. Names may be replaced independently with `--from-project-id` and
`--into-project-id`; each id is resolved inside `--workspace`, so an id from
another workspace returns 404 and reaches no mutation.

After `--confirm` the command also updates this client's own records, as
`repair-split` does: the checkout link filed under the source's name moves to
the target (a link the target already has wins), and every saved project
binding that named the source now names the target. Without that, a checkout
bound to the source keeps sending the removed project id, and `ai-memory run`
and `ai-memory workstreams` get 404 from it. The update is local to the
machine that ran the merge, and a failure there is reported as a warning
after the merge has been applied.

`--workspace` defaults to the nearest `.ai-memory.toml` marker's workspace, so
the command goes where that marker routes. In a checkout whose marker selects
a server profile (`server = "<name>"`, see [marker-file.md](marker-file.md)),
the dry run and `--confirm` both go to that profile's URL with its stored
token, never to the install's server with the config bearer. A profile that
does not resolve fails the command before anything is sent, and
`AI_MEMORY_SERVER_URL` still picks the server for one command.

The writer verifies both latest-page sets under the transaction. It refuses if
the source has an open session or an unexpired active managed-run lease.
Reserved scopes (`_global`, `_profile`, `_profile.<user id>`) are refused as
either source or target with `422` (dry run and `--confirm`, by name or by
project id), so a merge cannot expose a `restricted` project or promote project
grants onto a read-open shared scope, move a private profile into an ordinary
project reachable by workspace grants, or strand shared preferences or profile
entries.

A same-path collision produces a new version whose body is the target body, a
`<!-- ai-memory:merged-from workspace/source -->` marker, and the source body.
The target frontmatter wins; `expires_at`/`stale_after` survive only when both
sides were expiring. Its trust class (#2164) is the less trusted of the two
sides', so text compiled from a tool result keeps that class in the combined
page. The new page keeps the earlier creation time and receives
`stale` feedback naming the source, so `memory_lint` continues to report it
until a person or agent reconciles the combined prose. Every prior target and
source version remains under the target path and is available to history and
restore tooling.

SQLite commits the page histories, sessions, observations, handoffs,
embeddings, workstreams, map-reduce checkpoints and auxiliary project indexes
in one writer transaction. The wiki mutation lock snapshots the target tree
before installing the merged files and restores it if the transaction refuses;
after a commit it removes the now-empty source tree, refreshes scope manifests
and checkpoints the result.

The same writer transaction re-resolves every link whose literal target the
merge changes, so the live link graph matches a clean reindex of the merged
wiki (#2727). A bare `[[path]]` written in either project resolves against
both halves, a link naming the target (`[[<target>:path]]`, or
`[[<workspace>/<target>:path]]` from anywhere) also reaches the pages the
source brought, and one naming the source goes unresolved, since no project
carries that name any more.

A repository identity on the source (the git remote a checkout routes by, with
its derived name keys) moves to the target when the target has none, so later
captures and `ai-memory run` from that checkout resolve to the merged project
instead of opening a new one. A target that already belongs to another
repository keeps its own identity and the source's is dropped. A checkout of
the source's repository then needs `project = "<target>"` in its
`.ai-memory.toml` to keep landing in the merged project.

### `move-project`

```bash
ai-memory move-project --from-workspace default --project my-project \
  --to-workspace other-workspace --confirm
```

Moves a project into a **different** workspace. Unlike `rename-project`
(a same-workspace column update), this crosses the workspace boundary.

The `_global` preferences scope and private profiles (`_profile.<user id>`)
cannot be moved across workspaces: `POST /admin/move-project` refuses both
(by name or `project_id`) with `422`, and
`ai_memory_store::ops::move_project_workspace` refuses both with
`StoreError::InvalidProjectName`. `POST /admin/merge-workspace` checks every
source project first and refuses with `422` before moving anything when the
source workspace holds either; it also refuses `from` when it is `default`
(#3074), while merging another workspace into `default` remains allowed. A
workspace `_profile` remains movable with its workspace.

The destination decides which of two strategies runs, reported as
`moved_via` in the response:

**1. Fresh destination → `"true-move"` (lossless, the common case).**
When the destination workspace has **no** same-named project, the move is
a low-level re-stamp:

1. Resolve the source `(from_workspace, project)`. 404 on miss.
2. Reject `from_workspace == to_workspace` (use `rename-project`) → 422.
3. Get-or-create the destination **workspace** row (not a new project).
4. Take the wiki's exclusive mutation gate and run `op=move_project` admission
   webhooks with source names in `ctx.workspace` / `ctx.project` and
   destination names in `ctx.destination_workspace` /
   `ctx.destination_project`. A reject-policy webhook aborts before files or DB
   rows move.
5. While still holding that gate, check that the destination dir is still
   absent, then `fs::rename` the project dir
   `<wiki>/<from_ws>/<proj>` → `<wiki>/<to_ws>/<proj>` (atomic within one
   wiki root).
6. Re-stamp `workspace_id` across every domain table for the project in
   **one transaction**, keeping the same `project_id`
   (`projects`, `pages`, `sessions`, `observations`, `handoffs`, `audit_log`,
   auto-improvement state, SessionEnd consolidation jobs, map-reduce
   checkpoints (`consolidation_chunk_progress`), managed
   `workstreams`, pending cross-project messages on both ends, entities, page
   feedback, the pages' recorded source observations (`page_sources`),
   retrieval history (`retrieval_history`), purge tombstones, and the profile
   evidence). Native workstream
   sessions, runs, and events remain attached
   through `workstream_id`, and `page_embeddings` through `page_id`, so none of
   those rows need a direct re-stamp. The `links` rows stay attached by
   `page_id` too, but a project-only cross-project edge (`[[project:path]]`,
   workspace omitted) resolves against its source page's own workspace, so the
   same transaction re-resolves those edges in the source and destination
   workspaces against the moved project — rebinding to the destination's
   project, or going unresolved where it is absent — so the live graph matches a
   clean reindex of the unchanged Markdown (#2264). A workspace-qualified edge
   that names the moved project, under its old or its new workspace name, is
   re-resolved the same way wherever its source page lives (#2692). Bare
   same-project edges and workspace-qualified edges that name another project
   are unaffected.

After a true move or a completed copy-purge, the CLI updates its local
`show` checkout link. A true move also returns `moved_scope` with the
destination workspace and the preserved project ID. The CLI moves its
saved checkout bindings for that ID along with the link. For example, if
you renamed the project but kept the directory name, `run` still finds
the renamed project after you update the workspace in `.ai-memory.toml`.
An existing destination link or checkout choice takes precedence.

Direct admin API calls leave client registries untouched. Older servers
omit `moved_scope`, so only the link moves. Use `run --project-id <id>`
in the destination workspace to restore a missing binding.

Ordering is **rename-FIRST, SQL-commit-LAST**, so the **DB is never ahead of
disk**: a rename failure touches nothing; a crash between the two steps leaves
at most an orphan dir at the destination with the DB still wholly at the source
(recoverable), never a DB row pointing at a missing file. A SQL failure renames
the dir back, so the move is all-or-nothing unless the filesystem also refuses
the rollback, in which case the error names the manual repair. In-process page
writes/reindexes take the shared side of the same mutation gate and validate the
`(workspace_id, project_id)` pair before touching disk, so stale source writes
fail without creating orphan files after the move.

This is O(1) (one transaction + one rename), re-embeds nothing, and preserves everything: sessions, observations, handoffs and the full
supersession history all travel with the project.

**Live-session guard.** The server refuses (409) to move the project the
hook router has published as the *active* project (a live session's next
observation would carry a now-stale `workspace_id`). Pass `--force` /
`force: true` to override. That is still safe: the move republishes the active
pointer, and the wiki pair validator plus `(workspace_id, project_id)` insert
trigger (V18) reject stale writes cleanly, so the router re-resolves instead of
corrupting or creating old-workspace files.

**2. Destination already has a same-named project → `"copy-purge"`
(merge).** Two distinct `project_id`s can't be re-stamped into one (it
would collide on `UNIQUE (workspace_id, name)`), so the source's latest
pages are copied into the existing destination project via
`Wiki::write_page` (sanitization, link re-resolution, FTS, and, on
deploy, the admission/git-mirror webhooks all fire), source embeddings
are carried over verbatim, and only then is the source purged
(`merged_into_existing: true`, `source_purged: true`).

`--force` overrides only the hook router's active-project guard. It never
deletes a live managed-workstream lease during this destructive path; finish
or cancel that run before retrying. A true move keeps the same project and
lease ids, so it does not need this additional guard.

Copy-before-purge means any copy failure aborts **before** the purge,
leaving the source intact. An unreadable source file is skipped and also
blocks the purge (`source_purged: false`) so a fixed re-run is safe
(re-running is idempotent; copied pages just supersede). A **live managed
run** under the source blocks the purge leg the same way: the move returns
409 saying how many pages were already copied, and the source stays intact
until the session ends and the move is re-run.

**Same-path conflicts (`on_conflict`).** When a source page's path already
exists in the destination with a different body, frontmatter, title, tier, or
pinned bit, the policy decides (identical pages are always a no-op supersession
at the same path):

- **`block`** (default): abort the whole move with 409, listing the
  conflicting paths; the source is left intact. The safe default for a
  destructive op: nothing is overwritten or split silently. The operator
  resolves the conflicts or re-runs with an explicit policy.
- **`overwrite`**: the source page supersedes the destination page at the
  same path (the destination's prior version becomes history).
- **`duplicate`**: keep both. The source page lands at
  `<stem>-from-<src_workspace_slug>.md`, then `-2`, `-3`, … on
  further collisions. The `-from-` literal is the `DEDUP_FROM_TOKEN`
  constant in `crates/ai-memory-mcp/src/admin.rs`; if you ever
  change one, change the other. Wikilinks pointing at the original
  path are not rewritten, so the lossless `true-move` path remains
  the way to preserve paths and links.

Every conflict (overwrite/duplicate) is listed in the response `conflicts`
array (`path` → `moved_to`). Set the policy via `--on-conflict` on the CLI
or `"on_conflict": "block" | "overwrite" | "duplicate"` in the JSON body
for direct `/admin/move-project` callers. If resolving an existing identity-backed
destination promotes its legacy name first, the response includes
`manifest_warning` when that committed promotion's manifest refresh/checkpoint
fails; the CLI prints it.

**What does NOT migrate (merge case only):** the `copy-purge` path copies
only the source's latest pages and their embeddings. The purge then drops
everything else the source project owns, the same set `purge-project`
deletes: its `sessions`, `observations`, and `handoffs` (the raw episodic
capture log), its managed workstreams with their native sessions, runs,
events and `raw/workstreams/` segments, the cross-project messages it sent
or received, auto-improvement and profile-harvest state, session-consolidation
jobs, ingest deduplication keys, entities, page feedback, the observations each
page was compiled from (`page_sources`), per-session purge tombstones and
project grants. The moved pages start a fresh supersession chain (the real
page history lives in the wiki's git mirror). The append-only audit trail
remains, with references to the removed source ids. The `true-move` path has
no such loss.

> **Operational caveat: moving the project the current session writes
> to.** Lifecycle hooks stamp a bounded observation on every supported tool-lifecycle event into the
> session's project. If you move that very project mid-session, the next
> hook re-creates the source (`scratch`-style) under the old workspace.
> Before moving a live project, point the repo's `.ai-memory.toml` at the
> **destination** workspace first, so new hook events already land there
> and the move is a clean no-contention operation.

Failure modes:

- **Missing `--confirm`** → 400.
- **`from_workspace == to_workspace`** → 422 (use `rename-project`).
- **Source project not found** → 404.
- **Destination workspace directory already exists** (true-move only)
  → 409 with `WikiError::DestinationExists` body: the destination has on-disk content for the same `(workspace, project)` UUID pair
  without a corresponding DB row; refuse and let the operator
  reconcile manually.
- **Block-policy same-path conflict** (copy-purge merge only) → 409
  with `{"error": "...", "conflicts": [paths...]}` listing every
  conflicting path. Re-run with `on_conflict=overwrite` or
  `on_conflict=duplicate` to proceed.
- **True-move admission or SQL re-stamp failure** → 500 and no
  committed move. If a rare rollback double-fault happens after the
  directory moved but before SQL committed, the error includes the
  exact manual repair.

### `move-session`

```bash
# One session, page and history included (dry run: no --confirm)
ai-memory move-session 0192b6a1-4c2e-7d3f-8a5b-1234567890ab --to NAS_general
# Apply
ai-memory move-session 0192b6a1-4c2e-7d3f-8a5b-1234567890ab --to NAS_general --confirm
# Every session of a stray project, into another workspace, page regenerated later
ai-memory move-session --from-project tmp --to NAS_general --to-workspace home \
  --pages regenerate --confirm
```

Moves one session, or every session touching `--from-project`, into another
project, in the same or another workspace. Use it when a session was
captured under the wrong project (a `cd` into `/tmp` before sticky routing,
a subagent started in a scratch directory, a repo cloned under a temporary
name) and its observations should live with the project they are about.
Unlike `reorg`, which re-derives every session's project from its `cwd`,
this names the destination explicitly and leaves the rest of the store
alone. Sessions already rooted in the destination only get their stray rows
re-homed: the `sessions` row stays, every row of theirs still lying in
another scope is gathered into the destination, and the report says
`session_moved: false` with the counts. Messages the session sent and the
transcript that `ai-memory run` imported stay filed under the old project; a
later `purge-session` deletes the messages and counts the transcript events it
leaves. The batch form therefore sees a
session through a `sessions` row in the source OR observations stamped into
it, which is what empties a phantom bucket that holds only observations of
sessions rooted elsewhere (mid-session routing before sticky).

**Request.** `POST /admin/move-session` takes either
`{"session_id": "<uuid>", "workspace"?, "project", "pages"?, "confirm"?,
"force"?, "create"?}` or the batch form `{"from_workspace"?, "from_project",
"workspace"?, "project", "pages"?, "confirm"?, "force"?, "create"?}`.
`workspace` (the destination) defaults to the source workspace;
`from_workspace` defaults to `default`. For a batch, the CLI takes the source
workspace from `--from-workspace`, the checkout marker, or `default`, in that
order. The dry run includes the resolved `--from-workspace` in the suggested
`--confirm` command so you can run it from another checkout on the same
server. The destination flags `--to` and `--to-workspace` stay literal.

**What moves, per session, in ONE transaction:** the `sessions` row, every
`observations` row of the session (including any that landed in another
scope), the `handoffs` it produced (`from_session_id`), its
`session_consolidation_jobs`, `auto_improve_runs` and
`auto_improve_scheduler_claims`, its profile prompt `profile_candidates`
(`source_kind = 'prompt' AND source_ref = 'session:<id>'`), its
`ingest_keys`, its `retrieval_history`, its map-reduce checkpoints
(`consolidation_chunk_progress`), and its `sessions/<id>.md` page:

- `--pages move` (default): every version of the page is re-stamped into the
  destination and the file is renamed into the destination project
  directory, so the curated page and its supersession history follow the
  session (along with `page_feedback`, `query_page_signals`, and
  `entity_page_links` bound to those moved versions, and outgoing or incoming
  `links` whose resolved target changes with the move). Refused with `409` when
  the destination already has a latest page (or a page file) at that path;
  retry with `--pages regenerate` or resolve the destination page first.
- `--pages regenerate`: the source versions are retired (`is_latest = 0`),
  the session's `summary_page_id` is cleared when it pointed at them, and the
  file is removed, so the next consolidation of the session writes a fresh
  page in the destination (retired versions' audit feedback and query signals
  stay with those `is_latest = 0` rows in the source project). The file has to
  go: a page file left on disk with no latest row is re-indexed as a new
  latest page by the next reconciliation pass.

The file step follows the page rows the store sweeps. For a re-home, every
other project holding a latest `sessions/<id>.md` row has its file relocated
(`move`) or removed (`regenerate`), whichever project the request named as
the source; a file in a project with no latest row is left alone there,
except in the source project the request names, whose file is always handled
so the watcher cannot re-index it. More than one source file for one `move`
destination is refused like an existing destination file, before anything
moves.

The audit row (`op = move_session`) carries the operator when the request
was attributed. What does NOT move: `sessions.cwd` (historical truth; the
response carries `cwd_warning` when its basename is not the destination
project, since new sessions started there still resolve by basename unless a
`.ai-memory.toml` marker pins the project), other pages written during the
session (decisions, gotchas: pages are not tracked per session), handoffs the
session *accepted*, `auto_improve_proposals` (they have no `session_id`;
they target pages in the scope they were staged in), and feedback/signals
on source versions retired by `--pages regenerate`. With `--pages move`,
`page_feedback`, `query_page_signals`, and `entity_page_links` attached to
the moved `sessions/<id>.md` versions move with them, and links from or to
`sessions/<id>.md` re-resolve in the destination scope. The session page's
`page_sources` rows move with it. Another page left behind keeps the ids of
the observations it was compiled from, but those observations now belong to
the destination, so the source project lists them by id only.

**Order of operations (per session):** validate the destination (404 unless
`create`), reject a batch whose source is the destination (422; the single
form with the session's own project is a re-home), run the guards (the
open-session guard does not apply to a re-home, whose row does not move),
then, under the
wiki's exclusive mutation gate, fire `op=move_session` admission webhooks
(source names in `ctx.workspace`/`ctx.project`, destination names in
`ctx.destination_*`), move the file(s), and re-stamp SQLite. Disk goes first
and SQL last, as in `move-project`: a store failure renames the files back,
so the move is all-or-nothing unless the filesystem also refuses the
rollback, in which case the error names the manual repair. A `--confirm`
run takes a wiki checkpoint before and after; a batch takes one pair for
the whole run.

**Dry run by default.** Without `--confirm` the server runs the same
transaction and rolls it back, so the counts in the response are exact
(`dry_run: true`), and the CLI prints the exact command to apply. Nothing
is written and no audit row is left; with `--create` against a destination
that does not exist yet the dry run does not create it either: it reports
`would_create_project: true` with the counts of what would move (the CLI
says "would create project"), and only the `--confirm` run creates it.

**Guards (409 unless `--force`).** A session that is still open (no session
end recorded) may still receive events; a `pending`/`running` consolidation
job would write the page under the old scope; the batch form also refuses
the project the hook router has published as active, like `move-project`.
`--force` proceeds. A re-home (the session row already sits in the
destination) skips the open-session guard: the row does not move, so an
open session only has its stray rows gathered; the job guard still applies. Note that forcing an open session leaves the hook
router's per-session active pointer on the old scope until it expires;
sticky routing then keeps following the session row, which is now the
destination.

**Batch form.** Every session of the source scope moves one at a time, each
in its own transaction. The batch stops at the first refusal and the error
body reports `moved`/`total` and the sessions already moved (they stay
moved). A dry run of the batch shows the whole plan first.

Response (`MoveSessionReport`): `session_id`, `dry_run`, `session_moved`
(`false` for a re-home), `from`/`to`
(`{workspace, project}`), `summary` (`observations`, `handoffs`,
`consolidation_jobs`, `auto_improve_runs`, `auto_improve_claims`,
`page_versions_moved`, `pages_regenerated`), `page` (`moved` |
`regenerated` | `already in destination` for a re-home whose page rows all
sit in the destination | `none` when the session has no page anywhere),
`cwd`, `cwd_warning`, `would_create_project` (dry run with `create` only),
`pre_checkpoint` (only when the wiki tree had uncommitted changes before the
move), `checkpoint` (only when the move changed the tree), and
`manifest_warning` when `--create --confirm` resolves an identity-backed legacy
destination, commits its promotion, but cannot refresh/checkpoint `_meta.md`.
The batch surfaces the same warning and wraps reports in `{dry_run,
would_create_project?, from, to, total, moved, sessions: [...]}`.

Failure modes:

- **Neither `session_id` nor `from_project`, or both** → 400.
- **Session or destination not found** → 404 (pass `create` / `--create`
  to create the destination).
- **Batch source equals the destination** → 422 (the single form with the
  session's own project is a re-home, 200 with `session_moved: false`).
- **Open session (unless the row already sits in the destination), pending
  consolidation job, or active source project (batch)** → 409 without
  `force`.
- **Latest page or page file already at `sessions/<id>.md` in the
  destination** (`--pages move`) → 409; nothing moved.
- **Store failure after the file moved** → 500, file renamed back; the
  error names the manual repair if that rollback also fails.

**It drains every scope, not just the one you named.** Dependent rows are
matched by session id alone, so a session whose observations were scattered
across projects (pre-`sticky` mid-session routing, for instance) is gathered
whole. That is the point of the command, but it means a move can empty a
project you did not mention, and it is **not cleanly reversible**: moving the
session back later returns every row to a single project, and the original
per-row split is gone.

The dry run therefore names each scope it would drain, with counts:

```text
  gathering observations out of 2 scopes into default/acme-api:
    default/scratchpad: 3 observation(s)
    default/tmp: 1 observation(s)
  Note: this empties every scope listed above, not only the one named as the
  source. Moving the session back later returns all rows to a single project —
  the split shown here is not restored.
```

`POST /admin/move-session` reports the same list as `source_scopes`. Read it
before confirming.

### `reclaim-ledger-versions`

```bash
# Dry run — reports how many superseded ledger versions (and bytes) would go:
ai-memory reclaim-ledger-versions
# Apply, and rewrite the database to actually free the disk:
ai-memory reclaim-ledger-versions --confirm --compact
```

Before #660 the wiki indexer stored every rewrite of an OKF event ledger
(`log.md`, `log-YYYY-MM.md`) as a fresh page version. On a busy store those
superseded versions dominate the database (one report: ~95 % of a 45 GB store).
This online command deletes exactly that residue: a page version is removed only
when it is **not** the latest, is not a retention-decay version, its path matches
the ledger shape, **and** its own body opens with a `## [timestamp]` ledger hook entry, so a genuine page that merely happens to be named `log-2026-09.md` is
never touched, and no live/latest page is affected. Deletion runs through the
single writer actor in one transaction; derived rows (embeddings, links,
feedback) cascade, and the kept latest version's supersession back-pointer is
nulled rather than cascade-deleted, so the surviving page stays reachable.

It is dry-run by default and requires `--confirm` to write. Like `purge-*`, the
logical delete alone does not shrink the file: pass `--compact` to rebuild the
FTS index and `VACUUM`. `--drop-latest` (also content-gated) additionally
reclaims the latest ledger version when you no longer need the in-wiki ledger at
all. The preview and confirmed report count distinct selected paths and separate
superseded versions from live heads.

### `redact`

```bash
# Preview: where the current sanitizer rules match stored text. Changes nothing.
ai-memory redact --rescrub
ai-memory redact --rescrub --workspace default --project my-app
# Apply, and return the old bytes to the filesystem in the same request:
ai-memory redact --rescrub --confirm --compact
# One exact value no rule matches, piped in (root bearer required):
pass show old/db-password | ai-memory redact --rescrub --value-stdin
pass show old/db-password | ai-memory redact --rescrub --value-stdin --confirm --compact
```

A sanitizer rule only applies to text as it is captured. When a credential was
stored before a rule existed (a built-in rule added in an upgrade, or an
`[sanitize].extra_patterns` entry you add after a leak), `redact --rescrub`
re-applies the server's current rules to what is already stored (#3279). The
design is in [`design-redact-stored.md`](design-redact-stored.md).

It covers every stored text column a credential can reach: observations
(including their extension data and file paths), handoffs, agent messages (a
project's scope covers its inbox and its outbox), workstream transcript events,
session names and working directories, retrieval history, the audit log,
profile candidates, auto-improve runs and proposals, consolidation progress,
page feedback, and every page version. It also rewrites the hook event ledgers
(`log.md`, `log-YYYY-MM.md`) and re-renders pending proposal sidecars. A store
test fails when a new text column is neither walked nor excluded with a reason,
so a future table cannot escape it. The preview lists counts per table, the
kinds of redaction, and where they are: ids and page or file paths. It never
prints the matched text: a path or a name that holds the credential itself is
shown with that part masked.

- **Live pages** are read from their markdown file and written back through the
  wiki, so each gets a new version, keeps its trust class, and is embedded again
  when an embedder is configured. One git checkpoint follows. A page changed
  between the scan and the write is reported as skipped; run the command again.
- **Superseded versions are rewritten in place.** Otherwise `restore-page`
  could make an old version current and bring the credential back. Each version
  keeps its id and its place in the chain; only the matched text changes, its
  body hash is recomputed and its stored vectors are dropped. This is a
  deliberate exception to "a divergent write supersedes, never destroys"
  (invariant #16): no version is lost, only the credential inside it.
- **Entities** whose name matches are deleted; the next consolidation rebuilds
  what the pages still support.
- **Profile candidates** that match are deleted, because their key repeats the
  words of the statement.
- **Names and keys** (page paths, project and workstream names, harness ids)
  are scanned and never rewritten. A match is reported as `names_match`.
- **Proposals.** A pending proposal's row is redacted, its body hash
  recomputed, and its sidecar re-rendered. One whose target page was redacted
  in the same run fails its stale-target check at approval: regenerate it.
- **Batches and recovery.** Each batch of up to 256 rows is one writer
  transaction, so captures keep flowing between batches, and the FTS and CJK
  indexes change with the rows. A run that stops part way leaves every finished
  batch redacted; running it again finishes the rest. A second complete run
  reports nothing.
- **Allowlists.** `[sanitize].allowlist` applies. A page you wrote with
  `write-page --allow-text` is not remembered as reviewed, so the preview will
  list it; pass the same `--allow-text` entries to keep that text (root bearer
  required), or add them to the allowlist.
- **`--value-stdin`** removes one exact value as well, as `[REDACTED:literal]`,
  ahead of every rule and every allowlist entry. It is read from standard input
  only, never from an argument, and a terminal is refused so it is never
  echoed. It must be one line of 8 to 4096 bytes without surrounding spaces,
  and may not hold `[`, `]` or the word `REDACTED`, or be part of a
  `[REDACTED:<kind>]` marker, so it can never corrupt the markers already
  stored. It needs the root bearer on every install, and it is never logged,
  stored in the audit log or printed in the report. JSON-escaped and
  percent-encoded copies of the value are found too, and so are the
  lowercased copies that query signals and entity names keep.
- **Audit.** Each applied run writes one `audit_log` row (op
  `redact_rescrub`): the actor, the scope, whether a value was used, the
  counts and the `incomplete` codes. Never the value or `--allow-text`.
- **Concurrent writes.** Rows are scrubbed on a reader and written with a
  compare-and-set, so a row that changed meanwhile is skipped (`rows_skipped`)
  rather than overwritten; run the command again. A client that disconnects
  does not stop a run that has started.

**Exit status.** After an apply the command scans everything again in the same
request and reports what is left. It exits 0 when nothing the server can see
still matches its rules or the value (a copy stored as base64, compressed or
split is not recognized), 3 when a copy may remain, and 1 on an error. The report's
`incomplete` codes say why:

| Code | What to do |
|---|---|
| `matches_found` | a preview found matches: run it with `--confirm` |
| `matches_remain` | some were left (a page changed or its file was missing): run it again |
| `files_unreadable` | a project's event ledgers or proposal sidecars could not be read (the report names the workspace and project): fix the permissions or the link in its wiki directory, then run it again |
| `git_history` | old wiki commits hold the text, in a file, a file name or their message: see below |
| `git_history_unscanned` | the history scan stopped at 100,000 commits or failed |
| `names_match` | a page path, a name or a key holds the text (`names` in the report says which column): rename the project, or delete the page, then run it again with `--compact` |
| `raw_segments` | a managed-run transcript segment under `raw/` matches: see below |
| `free_pages` | rows that a redaction rewrote, or that a purge, a page delete or a retention sweep deleted, left old bytes in the database file: pass `--compact`, or run `ai-memory compact --confirm` |
| `wal_busy` | a reader kept the compaction from finishing: end long-running reads and run it again with `--compact` |

What it scans but does not rewrite, and what is still yours to do:

- **Rotate the credential.** Redaction removes copies; it does not make a
  leaked value safe.
- **Wiki git history.** Every earlier commit keeps the old text; the report
  lists the paths, and the ids of commits whose message holds it. Rewriting
  history breaks every clone, so it is your call: stop the server, take a
  `backup`, and use `git filter-repo --replace-text` on `<data-dir>/wiki` the way
  [the ledger section](#hook-event-ledgers-are-not-in-the-wikis-git-history)
  describes for ledgers. That option rewrites file contents only: add
  `--replace-message` for commit messages and `--path-rename` for a file name.
- **Managed-run transcript segments** (`raw/workstreams/<id>/segments/`). They
  are written outside the wiki, named by the hash of their bytes, and never
  read back; their indexed events are redacted. The report lists the segments
  that match. Delete them while no `ai-memory run` is active.
- **Copies outside the data directory**: backups, client spools, logs.

### Event-ledger sweep (`forget-sweep`, opt-in)

```bash
# Preview: which ledgers and how many bytes the sweep would delete.
ai-memory forget-sweep --dry-run
# Enable it (config.toml) — the sweep then deletes them on its schedule too:
#   [decay]
#   ledger_retention_months = 12
```

The hook event ledgers (`log-YYYY-MM.md`, one per project per month) are an
append-only audit trail that no ai-memory surface reads back: the indexer,
consolidation, the OKF migration and export skip them. On a busy project a
single month can hold hundreds of megabytes. With `[decay]
ledger_retention_months = N` (env `AI_MEMORY_DECAY__LEDGER_RETENTION_MONTHS`)
the forget sweep deletes a project's ledger once `N` whole UTC calendar months
have passed after its month ended. `0` (the default) keeps every ledger; a
negative value is rejected at startup.

What it will and will not delete:

- A file qualifies only when its name is `log-YYYY-MM.md` **and** its content
  opens like a ledger (the same content gate `reclaim-ledger-versions` and the
  indexer use). A page a person named `log-2025-01.md` is never deleted.
- The current month and the previous month are never deleted, whatever `N` is:
  the hook appender may still write to them.
- `log.md` (the unrotated ledger) is never deleted.
- Only the swept project's directory is looked at. The sweep that runs for one
  project never touches another project's ledgers.
- A deletion is the same blocking admission check a page delete is: webhooks
  subscribed to the `delete_event_ledger` op are consulted before the unlink,
  and a `reject`-policy webhook keeps the file. The sweep then counts it in
  the report's `ledgers_undeleted` and moves on (retried by the next sweep),
  exactly as a refused page delete is kept and retried. (Per-event *appends*
  to ledgers still bypass the chain, as before.)

How it deletes: through `Wiki::delete_event_ledger`, which takes the wiki
mutation guard, re-checks the name and the content gate, runs the blocking
admission check described above, and only then removes the file; the sweep
never calls `std::fs` itself. The hook appender does not take
that guard, so an append landing in the instant between the check and the
removal would be deleted with the file; that can only affect a month closed for
at least `N` months, which receives nothing except a very late event (and that
event recreates a small file). The database is never written: ledgers have no
`pages` rows since #660, and when a legacy row exists for a deleted ledger the
report counts it in `ledger_page_rows_left` and leaves it alone — run
`reclaim-ledger-versions` for those.

The sweep deletes the file from disk. The wiki's git repository keeps the
blobs a checkpoint already captured; deleting a ledger does not shrink
`wiki/.git` (that needs the repository to be compacted, which ai-memory does not
do).

### Token-call tool sweep (`forget-sweep`, opt-in)

Tool references on token calls (`token_call_tools`) can be retained indefinitely
(the default) or pruned by setting `[decay] token_call_tool_retention_days` to a
positive day count, or setting `AI_MEMORY_DECAY__TOKEN_CALL_TOOL_RETENTION_DAYS`.
The forget sweep prunes tool references of older calls only for closed sessions
in the selected workspace and project, in bounded batches using
`observation_prune_batch`. Calls (`token_calls`) and session usage totals
(`session_usage`) remain intact. A dry run (`--dry-run` / `dry_run=true`)
reports matching tool references in `token_call_tools_prunable` without deleting
anything.

### Expired inbox mail (`forget-sweep`)

An inbox message sent with `expires_at` (#2857) stops being delivered at that
instant. The forget sweep of the recipient project then deletes it while it is
still pending, and reports how many in `expired_messages`; a dry run counts them
without deleting. Claimed, cancelled and held messages are not touched: claimed
and cancelled mail stays until `ai-memory message purge` removes it. This pass
is always on, and changes nothing for mail sent without an expiry.

Broadcast mail (#2855) stays pending after sessions claim it, so the sweep
deletes it once it has expired however many sessions popped it, and its
per-session receipts (`agent_message_receipts`) go with it. A receipt also
leaves with its session (`purge-session`) and with its message under
`message purge` and `purge-project`; `merge-project` carries receipts along
with their messages.

### `consolidate-backfill`

If you enabled an LLM after capturing sessions, you can review one project's
rule-based summaries and choose which sessions to consolidate. Run as root
against a running server. Previewing returns only IDs and a count, oldest
first. It makes no provider calls.

```bash
ai-memory consolidate-backfill --workspace default --project demo --min-observations 8 --limit 20
# Replace UUID with an ID you reviewed. Repeat --confirm UUID to select more.
ai-memory consolidate-backfill --workspace default --project demo --confirm UUID
```

Confirmation lets the worker send session evidence to the configured
consolidation provider and write a new summary version. Provider charges may
apply. The JSON count on confirmation measures queued sessions. Check
`ai-memory status --json` for queue progress.

The minimum defaults to 8 retained observations and must be positive.
The limit defaults to 20 and ranges from 1 to 100. Use the same settings
when confirming. The server rechecks each ID and skips open or purged
sessions, changed observation counts, pinned, expired or replaced pages, and
sessions with any existing queue history. It never substitutes another ID.
Use `backfill-session-summaries` below for sessions missing a summary.

### `backfill-session-summaries`

Sessions that ended before `sessions/<id>.md` pages were written automatically can keep raw capture that `[decay] observation_retention_days` never prunes: they have neither a `summary_page_id` nor a watermark. This command writes the same rule-based page the idle auto-end writes, then stamps both fields in one compare-and-set per session. No LLM call, consolidation job or handoff is created.

```bash
# Read-only preview, capped at 200 sessions
ai-memory backfill-session-summaries --ended-before-days 30
# Apply one batch, then continue with the reported next_cursor
ai-memory backfill-session-summaries --ended-before-days 30 --confirm
ai-memory backfill-session-summaries --ended-before-days 30 --after '<next_cursor>' --confirm
```

`--ended-before-days` is required and positive; `--limit` accepts 1–2000 (default 200); `--workspace` and `--project` must be given together or both omitted to select every scope. Without `--confirm` the server only selects and reports counts, a sample of session ids and `next_cursor`: no page, pointer or watermark is written. A full batch returns a cursor; pass it back to skip the rows already examined, including lifecycle-only sessions. Each confirmed session CAS rechecks the end time, observation count, page version, pending jobs and purge tombstones seen at selection, so capture arriving during the batch skips that session instead of marking it summarised.

**Previewing raw observation retention**

`forget-sweep` can prune raw observations once their session has a live summary
page in the same project. It keeps capture that still needs consolidation,
including new observations from a resumed session. After pruning, the summary
remains, but the deleted events can no longer be searched or used to rebuild
it. Take an [online backup](#backup) first if you need to retain those events.

To preview a 30-day window before a scheduled sweep can apply it, set the
following in the **server's** `config.toml` and restart it:

```toml
[decay]
observation_retention_days = 30  # default: 0 (keep raw observations)

[maintenance]
forget_sweep_interval_secs = 0   # pause scheduled sweeps while previewing
```

```bash
ai-memory forget-sweep --workspace default --project my-project --dry-run
```

`observations_prunable` counts eligible rows and `observations_pruned` stays
zero during a preview. To apply the sweep to this project, omit `--dry-run`
after reviewing the full report. To resume scheduled sweeps across projects,
restore the previous interval and
restart the server. SQLite can reuse the freed space even if the database
file stays the same size.

### `repair-backfill-timestamps`

```bash
# Dry run: report what would change for this project
ai-memory repair-backfill-timestamps --project my-app
# Apply
ai-memory repair-backfill-timestamps --project my-app --confirm
```

Corrects `sessions.started_at`/`ended_at` for sessions an older `backfill`
already imported. `backfill` used to date every imported session at import
time rather than from the transcript's own event times, flattening the whole
imported history onto one day; a companion change fixes new imports, and this
command repairs sessions a pre-fix `backfill` already wrote.

The CLI is the only part that touches the filesystem: it re-reads the
operator's local harness transcripts read-only (reusing `backfill`'s own
session discovery, so it looks at exactly the sessions `backfill` itself
would import for this checkout), and for each one computes the transcript's
first and last event timestamp. For Qwen Code, both steps honor the same
runtime directory, including `advanced.runtimeOutputDir` in settings and
`~` in `QWEN_RUNTIME_DIR` or `QWEN_HOME`.

It resolves each transcript's session id the
same way the hook router does (`SessionId::from_native`: a UUID native id
as-is, any other native id hashed to a deterministic UUID v5), then posts the
candidate `(session_id, started_at, ended_at)` list to
`POST /admin/repair-session-times`, chunked at up to 2,000 candidates per
request (one transaction each) when the local batch is larger. The server is
the only part that validates and writes.

The CLI reads up to 16 pages of at most 4,096 events per transcript. If
the reader cannot reach the end within that limit, the CLI skips the session
so a partial time range cannot overwrite the stored dates.

**Request.** `POST /admin/repair-session-times` takes `{"workspace",
"project", "sessions": [{"session_id", "started_at_us", "ended_at_us"?}, ...],
"confirm"?}`. `sessions` is capped at 2,000 entries per request so a malformed
or oversized client request cannot grow the write-actor transaction
unboundedly; over the cap is a 400 before any scope lookup.

**Validation, per candidate, against the row this same transaction reads for
it (never the caller's belief about it):**

- **Scope containment**, exactly like `purge-session`: a `session_id` that
  does not belong to `(workspace, project)` (wrong scope or nonexistent) is reported `skipped: {reason: "not_found"}` and left untouched. The two cases
  are never distinguished, so an id existing in a different project is not
  leaked to the caller.
- **A no-op candidate is `"unchanged"`, not counted as repaired.** Checked
  before the flattened-signature judgement below, so an exact repeat is
  always a no-op regardless of whether the row happens to look flattened.
- **The bug's own signature is the gate, not the caller's say-so.** A row is
  only rewritten when its current `started_at` sits AFTER the candidate's own
  end (or start, when the candidate carries no end), which is the actual shape of
  "backfill dated this at import time". A row that already sits at or before
  that point is `"not_flattened"` and left untouched: this endpoint repairs
  the specific backfill bug, it is not a generic "set session times"
  primitive that would happily rewrite a correctly hook-captured session's
  real times. This also makes a re-run against an already-repaired session,
  or one a fixed `backfill` imported in the first place, a true no-op.
- **Sane times**: `started_at_us` and `ended_at_us` (when given) must be
  positive, and `started_at_us` must not be later than the end the row will
  actually have once the candidate lands (its own new end, or, when that
  stays unwritten, whatever end the row already had); otherwise
  `"invalid_time"` or `"inverted_times"`.
- **Never into the future**: either time more than five minutes past "now" is
  `"future_time"`. Clock-skew margin, not a real correction target.
- **Never closes an open session**: when the session's current `ended_at` is
  `NULL`, the candidate's `ended_at_us` is silently withheld; `started_at` is still applied, and the report marks that session `end_kept_open: true`
  rather than skipping it outright.

**Dry run by default.** Without `confirm: true` the server validates and
computes the exact would-be write inside a transaction it then rolls back, so
the report (`repaired`, `skipped`, before/after times) is the literal outcome,
not an estimate (same pattern as `move-session`). `--confirm` applies through
the single `WriterHandle`, one transaction per request (chunk).

**What it touches.** Only `sessions.started_at`/`ended_at` of rows already in
the requested scope, never `observations`, pages, or any other table, and
never a row outside `(workspace, project)`. Session identity (`sessions.id`
and its 3-tuple scope) is never written; this is a correction of two
timestamp columns on rows that already exist, not a move or a delete.
`observations.created_at` and the `sessions/<id>.md` page's own frontmatter
timestamps still carry the old import-day times after a repair. Only the
`sessions` row's two columns are corrected; regenerating the session page
(e.g. via a fresh consolidation) is what would bring its frontmatter in line.

**Reversibility.** A confirmed batch writes one `audit_log` row (`op =
"repair_session_times"`) per request with every repaired session's before/
after times in `detail`, and the CLI's human report prints the same old →
new values per session. An operator who kept either can restore the prior
values by hand; there is no automatic undo.

### `checkpoints`

```bash
ai-memory checkpoints
```

Lists recent wiki git commits, newest first. The short OID is enough for
`restore-page`, but the JSON output includes the full OID:

```bash
ai-memory checkpoints --json
```

From a checkout whose `.ai-memory.toml` selects a server profile, `checkpoints`
lists that profile's server, the same one `restore-page` targets, so an OID
printed here restores against the server that owns it. Set `AI_MEMORY_SERVER_URL`
(or run from an unrouted directory) to list the install-default server's history
instead.

What it is for:

- Finding the checkpoint just before a bad page write, delete, purge, move, or
  restore.
- Inspecting wiki history without shelling into the server's `wiki/.git` repo.

Startup creates a one-time `upgrade baseline: existing wiki tree before recovery
checkpoints` commit for existing data dirs whose wiki repo has zero commits.
Fresh empty installs still have no commit until there is content to save.

### `restore-page`

```bash
ai-memory restore-page --workspace default --project my-project \
  --path notes/foo.md --from <checkpoint>

# Restore a retained page version after merge-project moved its history
ai-memory restore-page --workspace default --project canonical \
  --path notes/foo.md --page-id <page-version-uuid>
```

Each omitted scope flag is resolved from the current directory; a non-empty
explicit value takes precedence over that default. An explicitly empty or
whitespace-only flag is refused before any request, so an unset shell variable
cannot restore a page in the checkout's project by accident.

What happens:

1. Server resolves `(workspace, project)` without auto-creating anything.
2. Server validates the page path. A `--from` revision is resolved to an
   immutable commit and checked for that page before taking a checkpoint, so
   `HEAD` or `HEAD~1` keeps its original meaning when uncommitted changes exist.
3. Server checkpoints the current wiki tree first (`pre-restore-page ...`) when
   there are uncommitted changes.
4. Server reads either the exact markdown blob for that project/page from git
   at `--from`, or the retained SQLite version identified by `--page-id` after
   verifying that it now belongs to the requested project and path. It shares
   the same-path lock with writes and watcher reindexing, including the read of
   current frontmatter used to preserve `generated.at`, then writes the content
   and upserts a new latest page row recording the restored version's bounded
   `trust_class` (falling back to at most `model_generated` folded with prior
   path/delete lineage when a git checkpoint has no matching `pages` row) so
   search, links, provenance, and `/web` agree with disk.
5. Server writes a post-restore checkpoint (`restore-page ...`) when the live
   tree changed.

Failure modes:

- **Workspace or project name not found** → 404, no mutation.
- **Invalid page path** → 422, no mutation.
- **Checkpoint or file not found** → 500 with the git/libgit2 error; any
  pre-restore checkpoint remains as an audit breadcrumb.
- **Page-version UUID is malformed** → 400 before a checkpoint or mutation.
- **Page version is absent or belongs to another project/path** → 404.
- **Session summary belongs to a purged session** → 409 for either source;
  no page row is added and any newly installed file is removed. Legacy
  summaries without `session_id` are also refused unless a live manual
  replacement survives at that path. A live current manual page remains
  restorable. An older retained manual version alone does not authorize a
  restore: without a live replacement, it cannot be distinguished from a
  legacy summary without `session_id` (#701). MCP `memory_restore_page`
  applies the same guard to its checkpoint restores.
- **Historical markdown is malformed or non-UTF-8** → 500, live file is not
  replaced.
- **SQLite rejects the restored version** (for example, the historical path
  collides with a current page under case folding) → 500, the previous file is
  restored or a newly created file is removed. If that rollback also fails,
  the error explicitly reports an inconsistent state requiring repair.

What it does not recover:

- Sessions, observations, handoffs, users, audit rows, access counters, and
  embeddings. Those live only in SQLite and require a full `backup` / `restore`
  if you need to roll them back.

### MCP `memory_restore_page`

The agent-facing counterpart of `restore-page`. Without `rev` it lists the git
checkpoints that changed one page, newest first, including the one that
deleted it; with `rev` it writes that version back as the page's new current
version.

It differs from `restore-page` in how the text gets back in. The checkpoint's
body and frontmatter (`title`, `tier`, `tags`, `pinned`, `expires_at`, `kind`,
`entities`, `abstract`, `relations`, `applies_to`, `enforced_by`,
`source_files`) go through the
same path as `memory_write_page`: the sanitizer, the admission chain, write
attribution and supersession all apply, and the version it replaces stays
reachable. Provenance `trust_class` matches `restore-page`: the new latest row
records the restored version's own `trust_class` when a matching `pages` row
survives, or at most `model_generated` folded with surviving and deleted-page
audit lineage when none does (never upgrading a `tool_result` or unindexed git
checkpoint into `operator_authored`). Metadata that `memory_write_page` would
refuse is refused here too,
before anything is written. Other frontmatter keys are not carried over.
Scope is resolved once, without creating anything, and the listing, the read
and the write all use that one project.

Before writing, `memory_restore_page` checks the checkpoint's original
frontmatter, including `session_id`, against the session-purge tombstone.
A purged session summary is refused with an invalid-parameters error,
leaving disk, index and git unchanged. A live current manual page at the
same path remains restorable; an older retained manual version without a
live replacement is refused because it is indistinguishable from a legacy
summary without `session_id`. Listing checkpoints and reading history stay
available to admins.

Who may call it: an admin, the same authority as `/admin/restore-page`. Git
history keeps every version the live wiki dropped, including pages a root
deleted, pages a session purge removed and expired pages the forget sweep
hard-deleted, so listing can name text that a restore must refuse. A DB
user or proxied operator is refused for both, even on a project they can write
and even for their own per-user slot. On a server that tells no operators
apart (anonymous loopback, or a root bearer with no users) the caller is root
and nothing changes. Over stdio there is no auth layer, and the caller already
holds the data directory.

Limits:

- Project pages only. Pages written with `scope: "profile"` live in the
  operator's profile and are not addressable here; restore them with
  `restore-page` on the profile's project.
- Listing walks at most 5,000 commits back from `HEAD`, off the async runtime,
  so a page untouched for longer than that lists no checkpoints. Use
  `ai-memory checkpoints` and `restore-page --from` for older history.
- A restored `expires_at` is kept as written. If it is already past, the page
  is hidden again at once and removed by the next forget sweep; restore an
  expired page with `memory_write_page` and a new expiry instead.

### Hook event ledgers are not in the wiki's git history

The raw hook event ledgers (`log.md` and `log-YYYY-MM.md` under each project)
are append-only logs that can reach hundreds of megabytes. Git stores every new
version of a file as a whole blob, and the server never packs or prunes the wiki
repository, so each checkpoint that followed a hook append added another copy of
the ledger: one install's `wiki/.git` grew to 3.49 GB. Nothing reads ledger
history back from git: `restore-page` and `checkpoints` work on pages, and
`backup` copies the data directory from disk.

Since this change a checkpoint leaves ledgers out of the commit. A file counts as
a ledger only when its name has the ledger shape **and** its first 8 KiB open
with a hook log entry (`## [timestamp] ...`, under optional frontmatter), the
same test the indexer and `reclaim-ledger-versions` use. A page that merely is
named `log-2026-09.md` stays versioned. The ledger file itself is never touched.
A ledger that an earlier version already committed is dropped from the git index
(`git rm --cached`) by the first checkpoint that sees it, so existing installs
stop growing without any step from you. The check runs when a checkpoint stages
files and does a bounded prefix read (at most 8 KiB) per check, never the
whole file; a ledger appended between that read and the commit is simply not in
the commit.

What this does **not** do: history already written keeps its old blobs, so
`wiki/.git` does not shrink by itself, and checkpoints taken before the upgrade
still contain old ledger versions. The server never rewrites or garbage-collects
that history. Shrinking it is an operator task, and it is destructive: every
commit id changes, so OIDs you noted from `ai-memory checkpoints` stop resolving,
and `git gc --prune=now` makes the old blobs unrecoverable. Stop the server, take
a `backup` first, and only then, as an example:

```bash
cd <data-dir>/wiki
# Let the upgraded server take one checkpoint first, so HEAD no longer tracks the
# ledgers, and copy them aside anyway: a history rewrite resets the working tree.
# The globs match by name only. If you keep an ordinary page named like a
# ledger, they also delete that page's history, so narrow them first.
git filter-repo --force --invert-paths \
  --path-glob '*/log.md' \
  --path-glob '*/log-[0-9][0-9][0-9][0-9]-[0-9][0-9].md'
git reflog expire --expire=now --all
git gc --prune=now --aggressive
```

Start the server again afterwards. `git filter-repo` is a separate tool and is
not installed with ai-memory.

### `backup`

```bash
ai-memory backup --to /tmp/ai-memory-backup.tar.gz
```

What happens on the server:

1. The wiki mutation barrier waits for admitted page mutations to finish.
   A blocking worker then holds the git adapter lock to pause ledger appends
   and checkpoints, takes a SQLite online-backup snapshot, and stages it with
   the wiki tree (including git history) in a private uncompressed tar file.
   The copy reads one SQLite snapshot, so commits by the live writer do
   not restart it. Later commits stay out of the backup. The WAL can grow
   until the database copy finishes and releases its read transaction.
   Page mutations stay paused until staging finishes.
2. The locks are released before compression. The server gzips the staged tar
   off the async runtime. `<data_dir>/config.toml` is included when present.
3. Response body IS the gzipped tarball
   (`Content-Type: application/gzip`).

This consistency point covers mutations made through the server's `Wiki`
instance and its git adapter. Pause external editors, direct SQL maintenance,
and git commands during a backup: they do not participate in those locks.
Config edits and hook ledger appends are not atomic transactions with DB
capture; the backup does not turn them into one. Staging needs temporary disk
space for the database and an uncompressed archive, plus the compressed output.
Allow time for staging when scheduling a large backup. There is no fixed
time limit: the copy takes as long as the database's size needs. Hook
processing can wait on the ledger lock, and events may accumulate in the
client spool. Prefer a quiet period for large stores. When the request goes
away (the client is stopped or disconnects), the worker stops at its next
check, between SQLite copy steps or before it stages the wiki tree, and
releases the locks. A wiki tree already being staged finishes first.

The CLI replaces `--to` after receiving the full response, reading the tar
records and verifying the gzip trailer. An interrupted download or a gzipped
gateway error page leaves the previous archive intact. These checks do not
verify the database contents. Use `ai-memory backup` before making changes that may
require restoring the snapshot.

When invoked through the Docker host wrappers (`bin/ai-memory` and
`bin/ai-memory.ps1`), `backup`, `backup-agents`, `export-okf` (`--to` / `-o`),
`restore`, and `restore-agents` (`--from` / `-i`) bind-mount an existing host
parent directory outside `$HOME`/`$PWD` (such as `/tmp` or `C:\Temp`) at
`/host-archive` (`:ro` for `restore` and `restore-agents`), while leaving
`/data` and `/data/*` to address the container's `/data` volume directly. For
non-`/data` host paths, writer commands also verify after container exit that a
non-empty archive file exists on the host, failing loudly if a remote
`DOCKER_HOST` or unshared VM directory kept the output off the local disk
(when `backup-agents` matches no assets, a matching image signals the empty
selection so the wrapper exits `0` without creating a host archive; archive-writing
runs and older images still enforce the host file check).

For `backup`, `backup-agents` and `export-okf`, the archive goes to `--to`.
A pipe reader that stops reading the report on stdout early leaves the
command's exit status intact, including the empty selection above. Download
and file errors still fail the command.

This tarball is an online **data snapshot**, not a complete host image. It
intentionally excludes `auth-tokens/`, the hook-side `auth-token` and
`auth-header` files, `raw/`, logs, models, and a config passed from outside the
data dir with `--config`. The included `<data_dir>/config.toml` is archived
verbatim and may itself contain inline root/proxy/recovery credentials, the
API-key pepper, or sensitive LLM headers. Always protect the snapshot as a
secret-bearing artifact. It is also code-bearing: a config can name commands
the server runs (`[auto_improve.eval]`), send consolidated memory to another
host (LLM provider URLs and headers, admission webhooks) and weaken redaction
(`[sanitize]`), so `restore` adopts it only when asked (see below). Excluding
the separate credential files limits the
copied auth material; omitting `raw/` avoids racing the actively appended
managed-workstream ledger. The SQLite snapshot still contains the searchable
managed-workstream events, but loses their immutable source copy.

For a move to another host, carry these beside the snapshot through a
separately encrypted or otherwise access-controlled backup:

- the config file the service actually loads, especially
  `[auth].token_pepper`; packaged systemd units keep it outside the data dir;
- `auth-tokens/` if existing root bearers must keep working (otherwise run
  `ai-memory auth enable` and rewire clients with the replacement);
- `raw/` when the immutable managed-workstream source ledger must be retained.

Do not copy hook credential files as the destination's wiring. Run
`install-hooks --apply` and `install-mcp --apply` there so paths, server URLs,
and credentials match the new host. Treat both the ordinary snapshot and the
separate material as sensitive: wiki content and SQLite can contain private
session data even though the archive excludes bearer files.

Current databases carry an Argon2id verifier for the API-key pepper. If a
restored database contains native API credentials but the destination loads a
different pepper, `serve` refuses instead of starting with keys that can never
authenticate. A database first opened by a version that predates this verifier
cannot prove which pepper created its existing hashes; for those older
snapshots, restoring the original external config remains mandatory. Restore
refuses such a database until the operator supplies that original pepper and
adds `--accept-legacy-api-key-pepper`, which seals a verifier into the staged
database before the live data is changed.

Restoring a backup follows the inverse:

```bash
# Stop the server first.
docker compose -f ~/deploy/ai-memory/docker-compose.yml down
# Restore (sysinfo refuses if the container is still running).
ai-memory restore --from /tmp/ai-memory-backup.tar.gz --data-dir /var/opt/docker/utils/ai-memory/data --force
# Start back up.
docker compose -f ~/deploy/ai-memory/docker-compose.yml up -d
```

The `--data-dir` flag points the CLI at the host-side path of the
docker volume (since `restore` runs directly on disk, not via the
HTTP admin API).

### `restore`

```bash
ai-memory restore --from <tarball> --data-dir <path> --force [--with-config] [--pre-migration-package]
```

Direct-disk operation. Refuses if any other `ai-memory` process is
alive (uses `sysinfo` to scan the process table).

Not a version rollback. The staged snapshot is opened with the **current**
binary (step 3), so its pending migrations run before the swap: restoring a
backup through a newer binary migrates that backup forward to the newer
binary's schema, and the restored store can no longer be opened by the older
one. To come back to an older version, run the older binary's (or the older
image's) `restore` against the backup you took before the upgrade, with the
older binary still at hand. And the boot does not guarantee a backup before
migrating: the only automatic pre-migration package is the 1.x→2.0 snapshot
(pass `--pre-migration-package` when restoring one of those boot-time full
data-dir snapshots; startup logs a boot warning naming the schema versions
whenever a schema migration runs without a package). Before any upgrade, run
`ai-memory backup` with the binary that is live.

Order of operations:

1. Check the data dir is empty (or the user passed `--force`).
2. Extract the tarball into a staging directory beside the live data
   (`<data_dir>/.restore-staging-<stamp>/`), validating every entry and
   reading the gzip stream through its checksum and size trailer. A missing
   or invalid trailer fails here even when every tar entry was readable.
3. Require an existing `db/memory.sqlite` snapshot with applied ai-memory
   migration history, then open the staged store so pending migrations run
   and the SQLite snapshot is checked, still without touching the live data.
   A database with no pages is valid; an absent, zero-byte or uninitialized
   database is refused rather than initialized into an empty replacement.
   A legacy database with API keys but no pepper verifier stops here unless
   the original pepper is configured and `--accept-legacy-api-key-pepper` was passed. When
   the live config is being kept (step 4) and the database holds API keys, the
   configured pepper must match the one the keys were hashed with, or the
   restore stops here too. This also applies when the archive has no
   `config.toml`, even with `--with-config`.
   If the archived config will be installed, its TOML syntax must also be
   valid before the swap.
4. Swap: rename the live `wiki/` and `db/` aside and move the staged copies
   into place. The archive's `config.toml` replaces the live config only with
   `--with-config` or when the data dir has none. Otherwise the live config
   stays and the archived one is saved as `<data_dir>/config.toml.from-backup`
   (`0600` on Unix), replacing an earlier copy there. If any rename fails,
   including saving this copy, the earlier moves are reversed. The previous
   data is deleted only after the swap and config placement succeed.
5. Print a summary, including where the backup's config went.

If you use `--config` to select a file outside the data directory, the
archive's config still goes inside the data directory. A server started with
the same `--config` will keep using that file, even after `--with-config`.
Restore checks that the explicit config's effective pepper matches the backed
up API keys before swapping the data.

A backup's `config.toml` can run commands and redirect data. Restore it, with
`--with-config` or by adopting `config.toml.from-backup`, only from an archive
you trust; review it first otherwise.

The live data is therefore untouched until the archive has proven usable.
A restore that fails in steps 2–3 leaves `wiki/` and `db/` exactly as they
were, which matters because a restore is usually attempted when no other
copy exists.

Failure modes:

- **Server still running** → exits with "another ai-memory process is
  alive (pid X); stop it before restoring" (same wording as `reset`).
- **Data dir not empty + no `--force`** → exits with "data dir not
  empty; pass `--force` to overwrite".
- **Truncated or corrupt tarball, an entry outside the allowed layout, or
  a snapshot the current binary cannot open** (for example a backup taken
  by a newer release) → exits with the error; the existing `wiki/` and
  `db/` are left as they were.
- **Missing, empty or uninitialized database snapshot** → exits before the
  swap. A restore requires the archive's `db/memory.sqlite` and its applied
  migration history; it never initializes a new store to fill in missing data.
- **Invalid TOML in a config that would be installed** → exits before the
  swap. When a live config exists, restore without `--with-config` to keep it
  and save the archived config beside it for review.
- **Migration history has a gap** → an earlier migration is unrecorded
  although a later one was applied. The staged store is refused, just as at
  normal startup. Keep the backup and report the history for review;
  `--force` does not bypass this check or repair the missing migration.
- **The live config's pepper is missing or does not match the backup's API
  keys** (live config kept) → set the live `[auth].token_pepper` to the
  original. If the backup contains `config.toml` and the server reads it
  from the data directory, restoring it with `--with-config` is another
  option. Without that file in the archive, carry the original config
  separately. The live data is left as it was.
- **Legacy backup has API keys but no pepper verifier** → restore the original
  `[auth].token_pepper` through the current config/environment and rerun with
  `--accept-legacy-api-key-pepper`. This flag confirms provenance; it cannot
  determine whether an unknown pepper is correct.
- **A rename in the swap fails and cannot be reversed** → exits with an
  `INCONSISTENT STATE` message naming the
  `<data_dir>/.restore-previous-<stamp>/` directory that still holds the
  pre-restore `wiki/` and `db/`, to be moved back by hand.

### `reset`

```bash
ai-memory reset --confirm
```

Direct-disk operation. Refuses if any sibling `ai-memory` process is
alive. Removes the contents of `wiki/`, `db/`, and `raw/` under the
configured data dir. `config.toml` is preserved.

Identical sysinfo guard to `restore`. The use case is "wipe and start
over", typically when changing major version with a breaking
migration, or when bootstrapping a new install on top of an old
data dir.

For a docker deploy where the data lives in a host-path bind mount,
you can also just `rm -rf <host-path>/*` after stopping the
container, but `ai-memory reset` is the cross-platform path that
works whether the data dir is local, bind-mounted, or in a named
volume.

### `reindex`

```bash
ai-memory reindex --data-dir <path>
```

If reindex reports a missing scope `_meta.md`, recover it before retrying.
Start the current server on the wiki's original SQLite database or a backup
that contains the affected scopes. Startup writes manifests from the workspace
and project rows in that database. Once the manifest at the reported path
exists, stop the server and retry reindex against a clean database.

Direct-disk lifecycle operation. Refuses if any sibling `ai-memory` process is
alive, and also refuses if SQLite already contains rows. `reindex` is a
rebuild-from-files path, not an in-place dirty-index repair.

Use it when the markdown wiki is intact but you intentionally want a fresh
SQLite migration lineage:

1. Stop the server or container.
2. Take a backup of the current data directory.
3. Move or remove `<data-dir>/db/memory.sqlite` and its WAL/SHM siblings.
4. Run `ai-memory reindex --data-dir <data-dir>`.
5. Run `ai-memory embed` after restart if you need embeddings rebuilt.

What is rebuilt:

- Workspaces and projects from `_meta.md`, preserving the UUIDs encoded in the
  wiki directory names. A workspace with a manifest is restored even when it
  has no project directories. Project manifests optionally carry the full hostful
  repository identity and its source; the manifest also records
  `canonical_name` and `legacy_name` as consistency assertions. Reindex validates the pair and
  assertions, then derives the indexed compatibility keys from the identity.
- Latest page rows, page links, and FTS from markdown files.

What is not rebuilt:

- Sessions, observations, handoffs, users/tokens, audit rows, access counters,
  and embeddings. Those are DB-only state; keep a backup if you need them.
- Page trust classes (`trust_class`, #2164). The markdown does not carry them,
  so every rebuilt page is `model_generated`, the class of a row whose origin
  was never recorded, rather than `operator_authored`.

Every scope directory carries the `_meta.md` manifest `reindex` reads its
workspace/project name from. Identity-backed project manifests also carry
optional typed `identity`, `identity_source`, `canonical_name`, and
`legacy_name` fields. Older manifests without those
fields remain valid and rebuild identity-less projects. The manifest is written
with the scope's first page, so a project that first appears while the server is
running is rebuildable from that moment on, with no restart required. The startup
backfill still runs on every boot and repairs manifests for scopes already in
SQLite, including scopes created by older releases.

#### Staged rebuild: a failed reindex is safe to retry (#2658)

`reindex` writes workspace and project rows before it reads the pages, so a
single page that fails to parse used to leave those rows committed in the live
database. The clean-store guard then refused the retry (`refusing to reindex
into a non-empty SQLite store (workspaces=1, projects=1)`) even after the
operator fixed the offending file, and the only recovery was a second, clean
data directory.

The rebuild is now **staged**: it builds into a throwaway database in a
`.reindex-staging-<pid>` directory beside `db/` (same filesystem), reading the
markdown from the real `wiki/`, and the finished database is published into
`db/` with a single rename only after the whole rebuild succeeds. This is the
"publish the SQLite output only on success" option from the issue, and it
follows the atomic-write invariant the rest of the wiki already uses.

Two properties make this correct and the simplest safe choice. First, the
clean-store guard runs first and requires **every** table empty, not just
pages, so a rebuild only ever starts from an empty store and nothing it writes
is irreplaceable. Second, because the live `db/` is never written until the
staged rebuild is complete, a failed run leaves it exactly as the guard found
it — empty — so a corrected retry starts clean with no manual cleanup. A failed
run also removes its staging directory; a staging directory left by a hard kill
is inert clutter that the next run clears, never a block on retry. The
alternative the issue raised — keeping a named failed-rebuild artifact and an
explicit discard flag — would add operator surface and a new disk state for no
gain over a rebuild that simply never dirties the live store.

### Link index repair at startup

The link index stores the links each page's Markdown yields, and a write
whose content matches the latest version is not re-indexed. So when the link
scanner changes what it records, pages nobody edits would keep the rows the
old scanner wrote. Before #3041 the scanner read wikilinks inside indented code
blocks, fences inside blockquotes and inline code spans that cross a line break
as links, and those rows showed up as extra backlinks and graph edges.
Before #3070 it kept character references in a Markdown link destination
verbatim, so `[R&D](notes/r&amp;d.md)` pointed at `notes/r&amp;d.md` while the
web page opened `notes/r&d.md`. Before #3204 it skipped a labelled wikilink in
a table cell, where the separator is escaped (`[[decisions/wal\|WAL mode]]`).
Version 4 also recovers links with escaped punctuation in a Markdown
destination, such as `[plan](notes/plan\(draft\).md)`, which the web UI
already opened as `notes/plan(draft).md`. Version 5 recovers links whose
label or destination wraps onto another line and links that use a Markdown
reference definition. A definition alone does not create a backlink.

`serve` repairs this once per scanner version, in the background, right after
startup. It walks the latest version of every page in every workspace and
project, `_global` and profile scopes included, re-derives the page's links
from the body and frontmatter stored in SQLite, and replaces that page's link
rows only when they differ. Each batch of pages is one writer transaction, so
live writes interleave with it. Page rows, versions, supersession chains,
files and wiki git history are not touched. The log records the outcome:
`link index repair completed` with the pages scanned and changed and the rows
removed and added.

The scanner version is recorded in the `backfill_watermarks` table
(`link_index_scanner_version`) only after a pass reaches the last page with no
page failing. A pass cut short by a shutdown or a crash records nothing, and
neither does one that skipped a page it could not read (logged as a warning
naming the page). The next start then scans again from the beginning; pages
already repaired cost a read and no write. A store with no pages records the
version without work, and once it is recorded later starts skip the scan.
Measured on a synthetic store: 5,000 pages took 0.3 s with every page changed
and 0.06 s with none, 50,000 pages took 3 s and 0.6 s, and a write queued
behind a batch waited at most 12 ms.

To repair one page by hand, reindex it: save its file (the watcher picks it
up) or let the reconcile pass read it. A reindex whose file matches the latest
version writes no new version but still refreshes that page's link rows.
`ai-memory reindex` rebuilds every link row, since it only runs into a clean
database.

### Map-reduce consolidation (opt-in)

`[consolidation] chunk_input_tokens` (env
`AI_MEMORY_CONSOLIDATION__CHUNK_INPUT_TOKENS`) is `0` by default: consolidation
keeps the single-request prompt. A positive value enables map-reduce only when
the normal projection would omit or truncate an observation. A session that
fits sends exactly the same request as before.

`chunk_input_tokens * 3 * input_token_safety_margin` effective characters is
the packing target for stages, not a per-call ceiling. Map stages split bodies
into ordered parts of at most 12,000 characters, still naming every
observation id, and pack those parts into blocks toward that target; a single
larger part opens its own block. Every call is hard-capped by
`max_input_tokens`. Grounding stays strict for any reused checkpoint: an id
cited outside its stage input, or an empty, ceiling-breaking, or out-of-range
extraction, fails terminally. Fresh stage calls recover through bounded
recursive halving (up to `MAX_SPLIT_DEPTH = 3`, at most eight leaves per block
or group, and `MAX_EXTRA_SPLIT_CALLS = 64` extra split calls per session):

- **Coverage holes:** a fresh map block that leaves input ids unaccounted splits
  in halves while split budget remains; at the split limit — or in any reduce
  group — unaccounted ids normalize into `no_durable_fact_ids` (removing
  duplicates, already-cited ids, and foreign ids) without altering grounded
  extractions.
- **Output-budget truncation:** a fresh map block or reduce group cut off at the
  provider's output budget splits in halves while split budget remains. At the
  split limit, a truncated map block fails closed, whereas a reduce group keeps
  its grounded input extractions unchanged without recording a checkpoint.
- **Fresh grounding breaks:** an ungrounded fresh map or reduce reply is
  discarded whole — never salvaging ids or extractions — and splits in halves
  while split budget remains. At the reduce split limit, grounded inputs pass
  through unchanged without a checkpoint (failing closed via strict-shrink if a
  round makes no progress). At the map split limit, isolated poison-pill parts
  may be dropped without a checkpoint only within a strict ceiling (`<= 5%` of
  map parts and `<= 3` parts, checked immediately during the map loop so
  systematic provider failures abort at once). If the run crashes before
  publishing, a resume retries an uncheckpointed dropped part; once the session
  page is published with `consolidation_marker`, checkpoints are pruned and any
  tolerated dropped part remains omitted from the published page.

Every split logs at warn level with counts only, never observation text or ids.
Reduce stages merge extractions until the final page prompt fits
`max_input_tokens` (at most eight levels). The published page carries a
`consolidation_marker` in its frontmatter: a crash between publication and
checkpoint cleanup reconciles without another LLM call, while a page written by
the agent is never reconciled or overwritten.

If planning refuses the session — more than 64 map blocks after packing or
halving, or a single part whose estimated request exceeds the ceiling —
consolidation falls back before any LLM call to the single-call projection,
logging a warn with the session, cause (`too-many-blocks` or
`part-does-not-fit`), and counts only, while leaving any prior map-reduce
checkpoints untouched. Mid-process `ChunkDoesNotFit` failures (a non-shrinking
reduce round or an oversized reduce group) stay terminal.

Completed stages live in `consolidation_chunk_progress`, keyed by
`(workspace_id, project_id, session_id, chunk_fingerprint)`. Fingerprints come
from content (prompt versions, model, observation text and ids, stage position,
plus the split marker for map sub-blocks and split marker + binary path for
reduce sub-groups), never from a timestamp; rows are pruned after publication.
Failed parents record no checkpoint, finished split halves record their own, and
a resume probes completed sub-block and sub-group checkpoints before calling a
parent so already-split stages cost no extra LLM call. A checkpoint from
another scope is invisible to a resume, so `move-session`, `move-project` and
`merge-project` carry a session's checkpoints into its new scope in the same
transaction. Where the destination already holds a stage under the same
fingerprint, its copy is kept and the incoming one dropped. The key must not
exceed `max_input_tokens`, and a positive value must leave room for one minimal
map part plus the fixed stage prompts at the configured safety margin.

## Operator workflows

### "Fresh start" (wipe everything)

For a docker / bind-mount deploy where data lives on the host:

```bash
ssh homelab
cd ~/deploy/ai-memory
docker compose down
sudo rm -rf /var/opt/docker/utils/ai-memory/data/*
docker compose up -d
```

Or via the CLI from any machine (slower but portable):

```bash
docker stop ai-memory   # so sysinfo guard passes
ai-memory reset --confirm   # against the same data dir
docker start ai-memory
```

### "Snapshot before risky op"

```bash
ai-memory backup --to "/tmp/ai-memory-$(date +%Y%m%d-%H%M).tar.gz"
# … do the risky thing …
# … oh no something broke …
docker compose down
ai-memory restore --from /tmp/ai-memory-2026-05-23-1530.tar.gz --force
docker compose up -d
```

### "Drop one experimental project, keep everything else"

```bash
ai-memory purge-project --project experimental --confirm
# Sibling projects (ai-memory, distrobox-gaming, …) untouched.
```

### "Rename a project after moving its directory"

```bash
ai-memory rename-project --from old --to new
# Future sessions in /path/to/new will append to the same project
# (the hook router stamps by basename(cwd) = "new"); past
# observations stay under that project too because the project_id
# is stable.
```

### "Reattach a session captured under the wrong project"

```bash
ai-memory move-session <session-id> --to my-project          # dry run
ai-memory move-session <session-id> --to my-project --confirm
# Or empty a stray project into the right one, then drop the husk:
ai-memory move-session --from-project tmp --to my-project --confirm
ai-memory purge-project --project tmp --confirm
```

### Wiki git history unreadable after a crash

Every repository handle the server opens carries `core.fsyncObjectFiles = true`
from `wiki/.git/ai-memory.gitconfig`, a file the git CLI never reads, so libgit2
syncs each object and ref before renaming it into place while `git status` in
the wiki stays free of git's deprecation warning for that key. Setting
`core.fsyncObjectFiles = false` in `wiki/.git/config` turns it off.
Before that, a power loss or kernel crash could keep a ref update while the
objects it names were never written: zero-length files under `.git/objects`,
`HEAD` pointing at one of them, and every later checkpoint failing with
`failed to parse loose object: invalid header`. The pages on disk are not
affected; only their history stops. At startup the server logs an `ERROR`
("wiki git history is unreadable") when `HEAD` does not resolve to a readable
commit.

The working tree is the source of truth, so repair points the branch back at
the newest intact commit and lets the next checkpoint record everything since.
Stop the server first, then from `<data_dir>/wiki`:

```bash
git fsck --full                        # names the empty objects and the bad ref
mkdir -p ../wiki-empty-objects         # move them out, don't delete them
find .git/objects -type f -empty -exec mv {} ../wiki-empty-objects/ \;
# Newest reflog entry whose commit and tree still read back:
for oid in $(awk '{print $2}' .git/logs/HEAD | tac); do
  git cat-file -e "$oid^{tree}" 2>/dev/null && echo "$oid" && break
done
git update-ref refs/heads/main <oid>   # the branch `git symbolic-ref HEAD` names
rm .git/index && git reset -q          # rebuild the index; pages are untouched
git reflog expire --stale-fix --expire=never --all
git fsck --full                        # clean (a dangling blob is harmless)
```

Start the server again; the next checkpoint commits the pages written after
that commit.

## Why this matters: the flat-wiki incident

Before the per-project disk layout (commits up to `e7b9a17`), the
wiki was flat: `wiki/<page-path>` regardless of project. Two
projects with the same `pages.path` shared one file on disk. The
`purge-project` handler then iterated and deleted those files,
clobbering pages owned by the sibling project. The DB rows for the
sibling survived (FK is scoped by `project_id`), but every `/web/`
click returned 404 because the on-disk file was gone.

The shipped band-aid was a `path_still_referenced` check before each
delete. The proper fix landed in `e7b9a17`: per-project disk roots
make path-collision structurally impossible, so both the band-aid and the
underlying class of bug are gone and lifecycle ops are safe by construction.

This is also why `rename-project` is free: the disk path is keyed
by surrogate `project_id`, while the project name can change. The rename
updates the project name and the affected link targets without moving files.
