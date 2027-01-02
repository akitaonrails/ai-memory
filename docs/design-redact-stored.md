# Redacting credentials already stored (`ai-memory redact --rescrub`)

Status: shipped in 3.9 (#3279, phase 2). This note records the design, the
boundaries it touches, and what is still open.

## Problem

The sanitizer runs once, when text enters the store. A rule added later
(a new built-in pattern, or an operator's `[sanitize].extra_patterns`) only
protects new writes. A credential captured before the rule existed stays in
every row that holds it, and until now the only way to remove it was to
delete the whole page, session or project. Nothing showed where the value
was stored either.

`ai-memory redact --rescrub` re-applies the server's current sanitizer to
text that is already stored and rewrites the rows where it now redacts
something. It previews by default and writes only with `--confirm`.

## Command and route

```text
ai-memory redact --rescrub                                   # preview, every project
ai-memory redact --rescrub --workspace W --project P         # preview, one project
ai-memory redact --rescrub --confirm [--workspace W --project P]
ai-memory redact --rescrub --confirm --compact               # and VACUUM afterwards
ai-memory redact --rescrub --allow-text "reviewed text" ...  # keep reviewed matches
pass show old/db | ai-memory redact --rescrub --value-stdin  # one exact value too
```

The CLI is a thin client for `POST /admin/redact`:

```json
{ "mode": "rescrub", "workspace": "W", "project": "P",
  "allow_text": [], "value": "…", "confirm": false, "dry_run": true,
  "compact": false }
```

- `dry_run` always wins, as on `purge-project` and `reclaim-ledger-versions`.
  A request with `dry_run: false` and no `confirm: true` is refused with 400.
- `workspace` and `project` go together. With both, scope resolves through
  `lookup_existing_scope`, so a missing project is a 404 and nothing is
  created. With neither, the run covers every project. A partial scope is a
  400.
- The route sits under `/admin/*`, so on a multi-user server it is root-only
  through the shared middleware. `allow_text` is additionally gated by
  `Capability::RedactionExemption`, as on `write-page --allow-text`.
- Only `mode: "rescrub"` exists. `value` adds one exact value to the run's
  sanitizer (below).

## Removing one known value (`--value-stdin`)

A credential no rule recognizes (a password, an internal token with no
prefix) can be removed by value. The CLI reads it from standard input only:
never from argv, where it would reach shell history and the process list,
and never from a terminal, where typing it would echo it. One trailing line
break is dropped; nothing else is trimmed. The value travels in the request
body and nowhere else.

The server gates `value` with `Capability::LiteralRedaction`, which is
root-only on every install, single-user included (anonymous gets 401, a
DB user 403): it can rewrite any stored text that contains the string, so
it is not a capability a client token should carry. The value must be one
line of 8 to 4096 bytes with no surrounding whitespace, and it must not
overlap the markers redaction writes: no `[` or `]`, not the word
`REDACTED` in any case, and not part of any `[REDACTED:<kind>]` this
sanitizer can write (`:literal`, `EDACTED:l`, `D:api_key`). Otherwise piping
`REDACTED` would turn every stored `[REDACTED:api_key]` into
`[[REDACTED:literal]:api_key]`. A refusal says which rule failed and never
quotes the value. `Sanitizer::with_literal` replaces it with
`[REDACTED:literal]` after control characters are stripped and before any
rule runs, so no allowlist entry, configured or passed with `--allow-text`,
can keep it. The value loses its control characters first, as stored text
does, or it could never match. The value lives only in that request's
sanitizer: it is never logged, written to the audit log, or echoed in the
report.

A stored copy does not always look like the value that was typed. The search
also finds it inside one or two layers of JSON string escapes (a tool result
kept as JSON, and JSON text quoted inside one), percent-encoded in whole or
in part with hex in either case, and with `+` for a space. The stored bytes of
the copy are replaced, whichever form it has. Query signals and entity
names keep a lowercased copy of what was captured, with each run of
whitespace collapsed to one space, so their walks also look for the value
folded the same way. Base64, compressed and split copies are not found.

## Audit

Every applied run writes one `audit_log` row (op `redact_rescrub`) through
the writer, after its last write and its re-scan, so the run never scans
its own row. The detail holds the actor's user and agent, whether the run
was scoped (the row's `workspace_id`/`project_id` say which project),
whether a value was searched for, how many `allow_text` entries were
passed, the rows, pages and files rewritten, whether it compacted, and its
`incomplete` codes. It never holds the value or the `allow_text` entries.
Previews and refused requests are not recorded.

## What the report contains

Per table: rows scanned, rows redacted (or that would be), rows skipped
because they changed between the scan and the write, and the number of new
`[REDACTED:<kind>]` markers. A histogram of redaction kinds. A bounded
list of locations: the table, workspace and project names, and a record that
identifies where the value was (the session id for observations and
retrieval history, the handoff or message id, the workstream id, the page
path). The report never contains the matched text or the value around it,
and the value is never accepted as an argument.

A name can hold the credential itself: a page called `notes/<token>.md`, or a
project named after one. In the report and in the server log, the path
segments that carry it are printed as `[REDACTED:name]` and the others stay
readable. `Sanitizer::mask_name` applies the check that refuses such a path
for a new page, plus the piped value. A plain `scrub` would also hide
ordinary names like `ops/.aws-setup.md`.

`names` counts, by table and column, the rows whose name or key carries a
credential (see [Names and keys](#names-and-keys)).

It also lists the wiki files it read (hook ledgers and proposal sidecars),
the copies it found but cannot rewrite, what is left after an apply, and
the reasons a copy may remain, and it tells the operator to rotate the
credential.

Every list is capped at 500 entries with a `*_truncated` flag, and the cap
applies while the run collects: a location past it is counted in the
totals and never stored, so a store with millions of matching rows does
not grow the server's memory with it. The one uncapped list is the work
list of live pages to rewrite, one small entry per matching page.

### Exit status

A run is `complete` only when nothing this server can see still matches
its rules or the value. It only counts what the rules can match: a copy
stored in a form they do not recognize (base64, compressed, split across
lines) is not detected. The built-in rules look through one layer of JSON
string escapes, one less than the search for a piped value. Otherwise `incomplete` names why, with stable codes:

| Code | Meaning |
|---|---|
| `matches_found` | a preview found matches |
| `matches_remain` | the scan after an apply still found some (a page changed or whose file was missing, a write that failed) |
| `files_unreadable` | a project's event ledgers or proposal sidecars could not be listed or read (a confinement refusal, an unreadable directory), so the run cannot tell whether they hold a match; `files_unreadable` in the report names the workspace, project and file kind |
| `git_history` | a wiki commit still holds a match, in a file, a file name or its message |
| `git_history_unscanned` | the history scan stopped at its commit cap or failed |
| `names_match` | a path, a name or a key carries a match; `names` says which column |
| `raw_segments` | a managed-run transcript segment holds a match |
| `free_pages` | old bytes of rows that a redaction rewrote, or that a purge, a page delete or a retention sweep deleted, are still in the database file, and no compaction ran in this request |
| `wal_busy` | the compaction ran, but a reader kept the WAL from being truncated, so the old bytes may still be there |

The CLI exits 0 for a complete run, 3 when a copy may remain, and 1 on an
error (a refused scope, value or caller). An apply re-runs the full preview
scan (every table, live pages, ledgers and sidecars) in the same request,
after the last write, so `matches_remain` reflects the state the command
left rather than the state it expected to leave.

`--compact` (`compact: true`) runs the same rebuild-and-`VACUUM` as
`ai-memory compact --confirm` in the shared single-flight slot and waits for
it. The command a preview prints includes the flag. Without it, or when
another compaction holds the slot, `free_pages` is reported.

The store remembers that a compaction is owed. Each batch that rewrites rows
sets the row `redact_reclaim_pending` in `maintenance_scheduler_state` in the
same transaction. So does every session, project, workspace and message purge,
every page delete, and every retention sweep that deletes rows. Migration V132
sets it once on a store upgraded with data in it, because nothing recorded
the rows deleted before then. Only an FTS rebuild, a `VACUUM` and a WAL checkpoint
that no reader blocked clears it. Any compaction counts, not only one that
`redact` started. While the row is set, every run reports `free_pages`,
previews included. Otherwise a second run would find no matches and
call the store complete while the old bytes were still in the file.

An apply that reports `names_match` sets the row too, after its own
compaction: renaming or deleting what the name points at frees those bytes
later. An apply with `--compact` always compacts, even when it finds nothing to
rewrite, because rows deleted by a version older than 3.9 left bytes that
nothing recorded.

## Stores covered

| Store | Columns | How it is rewritten |
|---|---|---|
| `observations` | `title`, `body`, `file_path`; `extension` (JSON) | in place, writer batch |
| `handoffs` | `summary`, `cwd`; `open_questions`, `next_steps`, `files_touched` (JSON) | in place, writer batch |
| `agent_messages` | `subject`, `body`, `evidence` | in place, writer batch |
| `workstream_events` | `content`; `metadata_json` (JSON) | in place, writer batch |
| `workstreams`, `sessions` | `cwd`; `sessions.display_name` | in place, writer batch |
| `retrieval_history`, `retrieval_history_hits`, `query_page_signals` | `query`, `notice`, `filters`; `explanation`; `query_text` | in place, writer batch |
| `audit_log` | `detail` | in place, writer batch |
| `profile_candidates` | `statement`, `quote`, `applies_to` | the row is deleted (below) |
| `auto_improve_runs`, `_proposals`, `_proposal_events`, `_rejections`, `_scheduler_claims` | summaries, warnings, bodies, titles, rationales, evidence, patches, decision reasons, event details, last errors; `config_json` (JSON), which holds eval command output | in place, writer batch; `body_sha256` recomputed |
| `session_consolidation_jobs`, `consolidation_chunk_progress`, `bootstrap_chunk_progress` | `last_error`; `extraction_json`; `pages_json`, `rationale` | in place, writer batch |
| `page_feedback`, `page_embed_failures` | `reason`; `detail` | in place, writer batch |
| live pages (`is_latest = 1`) | markdown file and row | `Wiki::write_page_if` |
| page history (`is_latest = 0`) and live hook-ledger rows | `title`, `body`; `frontmatter_json` (JSON) | in place, writer batch |
| `entities` | `name` | the row is deleted (below) |
| hook event ledgers (`log.md`, `log-YYYY-MM.md`) | file lines | in place under the git commit lock (below) |
| pending proposal sidecars (`_pending/auto-improve/<id>.md`) | file | re-rendered from the redacted row (below) |

Rows with no project (`audit_log` entries for server-wide operations,
`bootstrap_chunk_progress`) are walked only by a run without a scope; a
scoped run never reaches them, nor another project's rows.

### The coverage contract

`redact_coverage.rs` lists every `TEXT` or `BLOB` column the run does not
walk, each with a reason: an id, a digest, a vector, an enum or kind, an
actor, a key, a path, scope, provider name, a native harness id, a
timestamp, or a credential hash. A store test opens a fully migrated
database, enumerates every column of every table (`pragma table_info`,
skipping SQLite's own tables, the refinery history and the FTS virtual
tables with their shadow tables, which the triggers keep in step) and fails
when a column is neither walked nor excluded, is both, or is listed but no
longer exists. A migration that adds a text column therefore fails the
build until someone decides whether a credential can reach it.

`query_page_signals` and `session_consolidation_jobs` are `WITHOUT ROWID`
tables, so they are paged by `OFFSET` over primary-key order. A rewrite
changes no key column, so the order is stable within a run; a row inserted
concurrently ahead of the cursor can shift one row past a batch boundary,
which the verification scan reports and a rerun picks up.

### Entities are deleted, not rewritten

An entity name is derived from page text and unique per project. Rewriting
a leaked name to `[REDACTED:<kind>]` could collide with another redacted
entity, and a redacted name does not help retrieval. The row is
deleted (its links cascade) and the next consolidation rebuilds what the
pages still support.

### Profile candidates are deleted too

A candidate's `topic_key` is built from the sorted words of its statement, so
it keeps the words of a credential after the statement is redacted. The
candidate is deleted, and so is the `profile_entry_ledger` row with the same
key when the match was in the statement and no other candidate has that key.
While another project's candidate has it, the ledger row may be the record that
a user removed the entry, and deleting it would let the next harvest write that
statement into a page again. A ledger row whose candidate was
already gone keeps its key, and the run cannot recognize a credential in it.

### Names and keys

Page paths, link targets, project and workspace names, workstream names,
harness session ids and account names are lookup keys. Rewriting one would
change what it points at, so the run leaves them alone. It scans them, and a
match is counted in `names` and reported as `names_match`. To remove one,
rename the project, or delete the page, and run it again with `--compact`. A
page with no title or heading of its own is titled after its file name; its
rewrite stores the redacted title in the frontmatter, or every run would find
the page again. A scoped run reads the names
of its own project; account names belong to no project and are read only by a
run without a scope.

### Proposals and their sidecars

A pending auto-improve proposal is a row plus a sidecar file the reviewer
reads. The row is redacted with the other tables, and `body_sha256` is
recomputed from the redacted body so approval still verifies it. The
sidecar is then re-rendered from the row through
`Wiki::write_auto_improve_sidecar`, the same API that wrote it, which
sanitizes again on the way out. A proposal whose target page was redacted
in the same run will fail its stale-target check at approval, and must be
regenerated; that is the intended outcome for a proposal staged from text
that held a credential.

### Hook event ledgers

`log.md` and `log-YYYY-MM.md` are wiki-managed but are not indexed (#660)
and stay out of git; the hook path appends to them with `O_APPEND` under
the git adapter's commit lock. The run rewrites them line by line under
that same lock (`rewrite_lines_checked`), into a tempfile in the same
directory that replaces the file only when a line changed, so an append
cannot be lost between the read and the rename. Only a file whose content
passes the shared ledger gate is touched, and a symlink is never followed.
The source file is closed before the replace, because Windows will not
rename over a file the process still has open. A ledger whose rewrite fails
stays in `files` with `rewritten: false`. Its matches are counted again from
the file, and the run goes on to the other ledgers.

Plain-text columns go through `Sanitizer::scrub`. JSON columns go through
`Sanitizer::scrub_json` on the parsed value, so a key-and-value rule such as
`"password": "…"` sees the pair, and the column is rewritten only when the
parsed value changed. A JSON column that does not parse is scrubbed as text.

### Order

Raw history goes first (observations, handoffs, messages, workstream events,
retrieval history), so a consolidation that runs during the redaction
cannot rebuild a page from text that still holds the value. Live pages come
next, and page history last, because rewriting a live page supersedes the
old version, which then holds the value as history.

### Live pages go through the wiki

A live page is the markdown file plus its row. Changing only the row would
not last: the watcher re-indexes the file and brings the value back. So the
admin handler reads the file with `Wiki::read_page_async` and writes it back
with `Wiki::write_page_if(Latest(id))`, which sanitizes the body and
frontmatter, writes the file atomically, indexes the new version in the same
transaction, keeps the trust class (`None` inherits it), embeds the new
version when an embedder is configured, and runs admission webhooks with the
operator as actor. A page changed between the scan and the write fails the
precondition and is reported as skipped; the next run picks it up. A page
whose file is missing is reported, not rewritten. One git checkpoint is
taken after the pages are written.

Hook event ledgers (`log.md`, `log-YYYY-MM.md` whose content passes the
shared ledger gate) are not indexed since #660, so their live rows are
detached from the file. Those rows are redacted in place like history, and
the ledger files are rewritten line by line (see "Hook event ledgers"
above), not through `write_page_if`.

### Page history is rewritten in place

This is a deliberate exception to invariant #16 ("a divergent concurrent
write supersedes, never destroys"). The invariant protects a version a
harness or operator wrote from being lost to another write. Redaction does
not lose a version: every version keeps its id, path, position in the
supersession chain, author, trust class and timestamps, and only the
matched credential text changes. Without the exception `restore-page` could
make an old version current again and bring the credential back with it.
The rewrite recomputes `body_sha256`, and it deletes the version's
`page_embeddings` and `page_abstract_embeddings` rows, because those vectors
were computed from the unredacted text. Search excludes superseded versions
by default, so they are not re-embedded.

### Index consistency

Every in-place update is a plain `UPDATE` in one writer transaction per
batch. The existing triggers keep `observations_fts`, `pages_fts` and
`workstream_events_fts` in step inside that transaction. The CJK triggers
delete the derived row, and the same transaction inserts its replacement
from the new text and puts the CJK backfill watermark back, so no index is
left to a later background task (invariant #3).

## Batches, concurrency and recovery

The scan walks each table by `rowid` in batches of 256. Each batch is read
and scrubbed on the reader pool, the expensive part, and only the rows that
change go to the single writer, as one `WriteCmd` and one transaction. Each
`UPDATE` (or entity `DELETE`) is a compare-and-set: it applies only while
every walked column still `IS` what the scan read, and for a page version
while `is_latest` is unchanged. A row a capture or an edit changed in
between is skipped and counted in `rows_skipped`, never overwritten with a
scrub of stale text, and the re-scan after the run reports it if it still
matches. The writer therefore holds a transaction only for the updates,
not while up to 32 MiB of text is scrubbed. A preview is the scan alone.

Whether a column changed is decided by comparing the scrubbed text with the
original after control characters are stripped, not by counting markers: a
rule can swallow an old marker together with new matches (a URL-credential
rule spanning `[REDACTED:api_key]` and two new values), which removes a
credential while the marker count drops. The scrub is also repeated until
it stops changing (at most five passes), because a rule can match text an
earlier pass produced (`token=` followed by a marker); writing the fixed
point is what lets the re-scan after an apply find nothing. A seeded
property test over mixed markers, matches and prefixes checks both.

Files are read as bytes and scanned with invalid UTF-8 replaced, in ledgers,
raw segments and git blobs alike, so a stray byte cannot end a scan early or
hide the credential beside it. A ledger line rewritten this way keeps the
replacement characters. One exception: the shared ledger gate treats a file
whose first 8 KiB are not UTF-8 as "not a ledger" (#669), so such a file is
not rewritten as a ledger.

The apply runs on its own task. A client that disconnects, or a proxy that
times out, drops only the request future: the run finishes, every page
write completes whole, and the audit row is written.

A batch also stops once its rows hold 32 MiB of text, measured with
`length()` before the rows are loaded, and always takes at least one row. A
superseded pre-2.1.1 ledger version can be hundreds of megabytes, so 256 such
rows would otherwise be loaded at once.

A version whose only match is in its frontmatter keeps its title and body.
The CJK update triggers leave its derived row alone in that case, so the
rewrite re-indexes CJK only when the title or body changed.

Each batch commits on its own. A run that stops part way (a crash, a
restart, an error) leaves every committed batch redacted and every other row
as it was. Rerunning is the recovery: rows already redacted no longer match,
so the second run rewrites only what is left. The sanitizer's output does
not match its own rules (`[REDACTED:<kind>]` is not a credential), so a
completed run followed by another reports zero.

## Allowlists

The run uses the server's configured sanitizer, so `[sanitize].allowlist`
applies. A page written with `write-page --allow-text` (#2704) is not
recorded as such anywhere, so a rescrub would redact the reviewed text
again. The preview lists those pages by path; pass the same entries with
`--allow-text` to keep them, or add them to `[sanitize].allowlist`.

## Scanned but not rewritten

These copies are searched and reported, and keep the run incomplete
(exit 3), but the command does not change them.

- **Git history of the wiki.** Every page rewrite is a new commit and the
  old text stays in earlier ones. The run walks history from `HEAD` (up to
  100,000 commits, each distinct blob read once, under the project's
  directory for a scoped run) and lists the paths whose old versions still
  match. Rewriting published history breaks every clone and is the
  operator's call; `docs/lifecycle-ops.md` describes doing it with
  `git filter-repo`.
- **Managed-run transcript segments** (`raw/workstreams/<id>/segments/*.jsonl`).
  The hook path writes them directly, not through the wiki, and names each
  by the SHA-256 of its bytes, so a rewrite would break the name it is
  addressed by. Nothing reads them back: `workstream_events` holds the
  indexed copy, which is redacted. The run scans the segments recorded for
  the scope (only plain relative paths under `raw/`) and every other file in
  the segment directories of its workstreams, because a repeated upload can
  leave a segment that no event records. It lists those that match, so the
  operator can delete them.

## Not covered

- Backups, client spools, server and client logs, and any copy outside the
  data directory. The report lists them on every run.
- Copies encoded as base64, compressed or split, and a credential that sits
  behind two layers of JSON escapes when only a rule, not a piped value, looks
  for it.
