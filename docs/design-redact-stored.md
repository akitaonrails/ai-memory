# Redacting credentials already stored (`ai-memory redact --rescrub`)

Status: first slice shipped in 3.9 (#3279, phase 2). This note records the
design, the boundaries it touches, and what is still open.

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
ai-memory redact --rescrub --allow-text "reviewed text" ...  # keep reviewed matches
```

The CLI is a thin client for `POST /admin/redact`:

```json
{ "mode": "rescrub", "workspace": "W", "project": "P",
  "allow_text": [], "confirm": false, "dry_run": true }
```

- `dry_run` always wins, as on `purge-project` and `reclaim-ledger-versions`.
  A request with `dry_run: false` and no `confirm: true` is refused with 400.
- `workspace` and `project` go together. With both, scope resolves through
  `lookup_existing_scope`, so a missing project is a 404 and nothing is
  created. With neither, the run covers every project. A partial scope is a
  400.
- The route sits under `/admin/*`, so on a multi-user server it is root-only
  through the shared middleware. `allow_text` is additionally gated by
  `Capability::RedactionExemption`, exactly as on `write-page --allow-text`.
- Only `mode: "rescrub"` exists. The issue also proposes removing one known
  value read from stdin (`--value-stdin`); that mode is not built yet.

## What the report contains

Per table: rows scanned, rows redacted (or that would be), and the number of
new `[REDACTED:<kind>]` markers. A histogram of redaction kinds. A bounded
list of locations: the table, workspace and project names, and a record that
identifies where the value was (the session id for observations and
retrieval history, the handoff or message id, the workstream id, the page
path). The report never contains the matched text or the value around it,
and the value is never accepted as an argument.

It also lists what the run did not touch (below) and tells the operator to
rotate the credential and to run `ai-memory compact --confirm` so the old
bytes leave the database file.

## Stores covered

| Store | Columns | How it is rewritten |
|---|---|---|
| `observations` | `title`, `body` | in place, writer batch |
| `handoffs` | `summary`; `open_questions`, `next_steps`, `files_touched` (JSON) | in place, writer batch |
| `agent_messages` | `subject`, `body`, `evidence` | in place, writer batch |
| `workstream_events` | `content`; `metadata_json` (JSON) | in place, writer batch |
| `retrieval_history` | `query`, `notice`; `filters` (JSON) | in place, writer batch |
| live pages (`is_latest = 1`) | markdown file and row | `Wiki::write_page_if` |
| page history (`is_latest = 0`) and live hook-ledger rows | `title`, `body`; `frontmatter_json` (JSON) | in place, writer batch |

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
detached from the file. Those rows are redacted in place like history; the
ledger files themselves are listed as not covered.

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

The scan walks each table by `rowid` in batches of 256. In apply mode each
batch is one `WriteCmd` on the single writer, which reads the batch, scrubs
it and updates it in one transaction, so a capture waits at most for one
batch and no compare-and-swap is needed. A preview runs the same scan on the
reader pool and never touches the writer.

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

## Not covered by this slice

- Git history of the wiki. Every page rewrite is a new commit, and the old
  text stays in earlier commits. Rewriting git history is out of scope for
  #3279; `docs/lifecycle-ops.md` describes how to do it by hand.
- Wiki files without a row: hook event ledgers (`log-YYYY-MM.md`), the
  `raw/workstreams/` ledgers, and pending proposal sidecars.
- `auto_improve_proposals` (its body is checked against a sidecar file and a
  stored hash at approval time, so it needs its own rewrite path),
  `profile_candidates`, `audit_log.detail`, `sessions.display_name`.
- Bytes left in free pages and the WAL. Updated rows leave their old bytes
  in free pages until a `VACUUM`. `ai-memory compact --confirm` rebuilds the
  FTS indexes, vacuums and truncates the WAL; the report tells the operator
  to run it. A strict mode that treats a blocked checkpoint as unfinished
  and re-searches afterwards is open.
- Backups, client spools, logs, and any copy outside the data directory.
- `--value-stdin`: removing one known value that no rule matches.
- A schema test that fails when a new text column is neither covered nor
  exempted.
