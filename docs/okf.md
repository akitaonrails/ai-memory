# OKF conformance (2.0)

## What this buys you

Your memory is portable beyond ai-memory. Hand a project bundle to a
teammate who runs a *different* OKF-aware tool, or no tool at all,
and they read your decisions, gotchas and procedures as ordinary
markdown with standard metadata:

```bash
ai-memory export-okf --project myproject -o myproject-bundle.tar.gz
```

The export uses the server profile selected by the checkout. Pass
`--workspace` and `--project` to select the bundle on that server.

The receiving side unpacks a directory of `.md` files where every page
declares its `type`, provenance (`generated`, `sources`) and freshness
(`stale_after`) in the vocabulary Google's Open Knowledge Format
standardized. The files are greppable, open in Obsidian, and import into
anything OKF-aware. Nothing is locked in: the export is a validated copy of
the files ai-memory already stores its memory in.

Local wikilinks become ordinary Markdown links in an exported bundle,
including links that explicitly name the bundle's workspace and project.
Labels with brackets or backslashes remain valid link text. In both the
web UI and the export, `[[notes/team|<dev@example.org>]]` links to the team
page. The angle brackets and email address are part of the label. Reindexing
the extracted concept files preserves their link targets. On a nested page,
a link to a page in the same directory or below starts with `./` and any
other climbs with `../`, so it names the same page whether a reader resolves
it from the concept's directory or from the bundle root.

The link index and OKF export skip code, raw HTML blocks and inline HTML
comments. For example, `<!-- superseded by [[decisions/other]] -->` in an
ADR template stays as written and adds no backlink. Links in prose between
inline tags such as `<span>[[notes/setup]]</span>` still work. On upgrade,
the server refreshes the link index once without rewriting wiki files.

A page link preceded by an exclamation mark, such as `![[notes/setup|Setup]]`,
stays clickable in both the web UI and the exported Markdown. The export
escapes the `!` so Markdown readers keep the punctuation and follow the link.
Ordinary images such as `![map](map.png)` keep their image syntax.

Backup and OKF export downloads replace their output only after the whole
response arrives and the CLI checks the tar records and gzip trailer. An
interrupted download or a gzipped HTML response leaves the previous archive intact.
New files and replacement symlinks are private; existing regular files keep
their permissions and still require write access. Read-only files and
directory destinations are refused. A symlink target is never changed.

The rest of this page is the design: how conformance is enforced and
how existing stores migrate.

---

ai-memory's wiki is natively an **Open Knowledge Format** bundle from
2.0 on: every page a consumer reads off disk is a conformant OKF
concept file, and a project's wiki directory is a conformant bundle.
"Native" means the wiki files *are* the OKF files, so no export step
forks the truth (an `export --okf` / `import --okf` pair still exists
for moving bundles across tools).

## Target: OKF v0.3

Spec: `open-knowledge-format/open-knowledge-format`, `SPEC.md` (OKF v0.3,
2026-11-18; graduated from `GoogleCloudPlatform/knowledge-catalog`
`okf/SPEC.md`). Native bundle projections and `export-okf` emit OKF v0.3 while
remaining backward-compatible with OKF v0.2 bundles on disk (§12.1). Summary of
what conformance and validation cover:

- every concept `.md` file: parseable YAML 1.2 mapping frontmatter with a
  non-empty **`type`** (§3.2, §4.1);
- non-concept `.md` files without `type` (`README.md`, `AGENTS.md`,
  `CONTRIBUTING.md`, `SKILL.md`, and frontmatter-less `log.md` / `log-YYYY-MM.md`
  ledgers) do not cause false conformance failures (§3.2, §9, §11.1);
- bundle-root `index.md` declares **`okf_version: "0.3"`** (validation accepts
  both `"0.2"` and `"0.3"`) and **preserves** any existing `title`,
  `description`, `license`, and `x-*` extension fields whenever `index.md` is
  regenerated or exported (§8.1, §13.3);
- reserved names `index.md` / `log.md` follow §8 and §9 when present
  (subdirectory `index.md` and `log.md` carry no frontmatter);
- actor fields (`generated.by`, `verified[].by`, `sources[].author`) support
  `human:<id>`, `team:<id>`, `process:<id>`, `<scheme>:<id>`, and
  `<producer>/<version>` (§7, §13.2);
- dynamic trust tiers (`unverified`, `machine-confirmed`, `human-reviewed`)
  evaluate **only current** verification events (`verified.at >= generated.at`),
  and only individual `human:<id>` verifiers grant `human-reviewed` (`team:`,
  `process:`, and `<producer>/<version>` grant at most `machine-confirmed`,
  §5.3, §7, §13.1);
- timestamps accept both RFC 3339 `date-time` with an explicit UTC offset and
  bare `YYYY-MM-DD` dates (`00:00:00Z` UTC start of day, §5, §13.2), while
  rejecting offset-less date-times;
- links and §6.2 path fields (`superseded_by`, `resource`,
  `sources[].resource`, `computation`, `executor.resource`,
  `attester.resource`) resolve `/`-prefixed paths from the bundle root and
  unprefixed paths from the concept's own directory, with §12.1 bundle-root
  fallback for `"0.2"` bundles and strict rejection of `..` escapes above the
  bundle root;
- consumers MUST tolerate unknown keys (including `x-*` extensions), so all
  ai-memory extension fields remain spec-safe (§4.1, §13.3).

## Field mapping

Ordinary Markdown links use URL path encoding: `notes/my%20note.md` points
to `notes/my note.md`. Import and the web UI decode that path once before
resolving it, and both resolve it the same way. A path starting with `./` or
`../` is read from the linking page's directory. A bare path such as `b.md`
or `concepts/b.md` on a nested page names the bundle-root page when it
exists, else the page in the linking page's directory when that exists, and
otherwise the bundle-root page (#2839). For an extensionless link such as
`[setup](guide#setup)`, the web UI opens the matching `guide.md` page if
it exists. A trailing slash such as `guide/` still opens the directory.
A literal percent sequence in a filename uses `%25` in a
Markdown URL, while `[[wikilinks]]` continue to name literal page paths.
When exporting a wikilink such as `[[notes/my note#first step]]`, the
exporter encodes spaces in the destination as `%20` for OKF readers (§6)
and leaves the label unchanged. If encoding would push the destination
past the link indexer's scan limit, the wikilink stays literal so reimport
keeps the target. Exported wikilink destinations also encode `&` as `%26`,
so a filename such as `notes/a&copy;.md` keeps its literal spelling when
a Markdown reader interprets character references.

| OKF key | ai-memory source |
|---|---|
| `type` (required) | derived from path family + existing frontmatter: `sessions/` → `Session Summary`, `_rules/` → `Rule`, `gotchas/` → `Gotcha`, `decisions/` → `Decision`, `procedures/` → `Procedure`, `concepts/` → `Concept`, `notes/` → `Note`, `runbooks/` → `Runbook`, `_slots/` → `Invariant`/`State` (from `slot_kind`), `_lint/` → `Lint Report`, `_pending/` → `Pending Note`; `kind:` frontmatter (`fact`/`note`/`procedure`/`decision`) wins over the path default when present |
| `title` | `conform_frontmatter` preserves an explicit `title:` but does not add one on write. For a missing or blank title, `export-okf` uses the first `#` heading or falls back to the path stem. It skips code blocks (even inside lists) and raw HTML blocks. The wiki file stays unchanged |
| `description` | `conform_frontmatter` fills it from `summary` at write time, when present. `export-okf` additionally falls back to `abstract` when `summary` is absent, but only in the exported copy, so a page with neither at write time still has no `description` until it is exported |
| `tags` | already written |
| `generated.by` | actor convention (§7): `process:ai-memory/<version>` for the zero-LLM consolidator and system writers; `<provider>/<model>` (e.g. `openai-compat/qwen3:32b`) for LLM-written pages; `human:<user>` for wiki edits attributed via the watcher; `team:<id>` and other `<scheme>:<id>` actors preserved on imported/hand-edited concepts |
| `generated.at` | the page version's `updated_at` (or preserved valid RFC 3339 / bare `YYYY-MM-DD` timestamp on imported concepts) |
| `verified` | optional `{ by, at }` or `[{ by, at }, ...]` verification events (§5.2); `okf::derive_trust_tier` counts only current events (`verified.at >= generated.at`) and grants `human-reviewed` solely to `human:<id>` (`team:`, `process:`, and `<producer>/<version>` cap at `machine-confirmed`, §5.3) |
| `sources` | session provenance: pages already stamped with `session_id`/`agent` get `[{resource: "ai-memory://session/<uuid>", author: "process:<agent>"}]`, the `process:<id>` actor form (§7), since a per-harness semantic version can't be reliably derived |
| `stale_after` | existing `expires_at` (TTL), when present: an RFC 3339 value verbatim, other accepted times in UTC, or a bare `YYYY-MM-DD` `expires_at` rendered as the end of that day in UTC (`2026-10-01T23:59:59.999999Z`) so TTL sweeps and OKF consumers agree (since OKF v0.3 §5 reads a bare `YYYY-MM-DD` timestamp as `00:00:00Z` start of day); standalone/imported bare-date `stale_after` values are valid and preserved verbatim |
| `status` | `deprecated` when TTL-expired or retired; otherwise omitted (spec default `stable`) |
| `superseded_by` | optional §5.4 / §6.2 relative path (`/`-prefixed from bundle root or concept-directory-relative) naming the replacement concept for a `deprecated` page; validated against `..` bundle-root escapes |

Extension fields kept verbatim (unknown keys are conformant): `tier`,
`kind`, `slot_kind`, `entities`, `pinned`, `consolidated`,
`session_id`, `agent`, `summary`, `expires_at`, `source_files`.
`source_files` (`[{path, commit}]`, the repository files a page describes) is
deliberately a separate key: OKF `sources` holds the page's session
provenance, and the two never share entries.

## Bundle boundary

One **project scope directory = one bundle**: the portable unit of
knowledge is a project. Each project dir gets a generated `index.md`
(frontmatter `okf_version: "0.3"` plus any preserved `title`, `description`,
`license`, and `x-*` keys from an existing root `index.md` per §8.1; body =
directory listing). The exported index links only to directories with
at least one file in the archive, including files in subdirectories.
The existing `_meta.md` scope manifest is unchanged: it is ai-memory's
identity record, and `index.md` is the OKF-facing description.
`log.md` is not adopted: git is the log.

When exporting a v0.2 or unversioned bundle as v0.3, `export-okf` adds a
leading `/` to path fields that reach an archived file through the legacy
bundle-root fallback. An existing directory-relative target keeps priority,
and the wiki on disk stays unchanged.

OKF v0.3 §3.1 reserves `index.md` and `log.md` at every level. If a concept
page (one with `type` frontmatter) occupies one of those names at any depth,
the export refuses with that page's path rather than silently dropping it;
rename the page and export again. A frontmatter-less file at a reserved name
is raw capture, not a concept, and is skipped; non-concept repository docs
without `type` (`README.md`, `AGENTS.md`, `CONTRIBUTING.md`, `SKILL.md`, §3.2)
ship untouched without false conformance errors, and dot-prefixed entries are
ignored (§3.2).

OKF paths are case-sensitive (§6), and only a name ending in `.md` is a
concept (§3.2). ai-memory accepts a page path such as `notes/UPPER.MD`, so
the export refuses a page whose extension is `.MD`, `.Md` or `.mD` and names
it, rather than returning a bundle without it. Rename the page to end in
`.md` and export again.

Export excludes the project's root `_pending/` proposal staging directory.
An identically named directory below a concept family, such as
`notes/_pending/`, contains ordinary concept pages and is included.

The hooks *do* write a raw per-month event ledger at the project root
(`log-YYYY-MM.md`: `## [ts] event | title` lines, no frontmatter). It
is capture, not a concept file, so the export drops it exactly as it
drops `log.md`, and the conformance gate never sees it (#748). The
exclusion is content-gated, the same way the migration scan's is
(#669): an ordinary page that happens to be named `log-2026-09.md`
still ships in the bundle and still has to declare a `type`.

## Enforcement: one choke point

Every page write funnels through `ops::upsert_page_in_tx`. A
deterministic `okf::conform_frontmatter(path, frontmatter, meta)`
normalization runs there for every new version: fills `type` /
`generated` / `sources` / `stale_after` from the mapping above,
touches nothing already present, invents nothing non-derivable.
Determinism matters: the identical-content idempotency check hashes
frontmatter, so conforming the same input twice must yield identical
bytes.

## Migration of existing stores

Order is fixed; each step gates the next:

1. **Proactive backup, first, always.** The migration compresses the
   entire data dir (wiki, SQLite DB, manifests) to
   `~/ai-memory-backup-pre-2.0-<date>.tar.gz` (outside the data dir),
   fsyncs it, verifies the archive is listable and size-sane, and **aborts if the
   backup cannot be written or verified**. The archive path is recorded
   in the wiki meta manifest.
2. **In-place frontmatter rewrite.** Same page id, same version row,
   body untouched, `updated_at` untouched: no version explosion, no
   embedding invalidation, no `updated_at` stampede. One git commit
   ("okf-migration") on the wiki, after a pre-migration checkpoint
   commit. Reindex afterwards.
3. **Generation marker**: the migration ships as a `WikiMigration`
   (tracked in the `wiki_migrations` table), and the runner now refuses
   to open a wiki whose table records a migration this binary does not
   know (`NewerWikiFormat`). This is the downgrade guard mirroring the DB
   schema-ahead rule. Scope `_meta.md` manifests get their `type` only;
   they are identity records, not concept pages.
4. **Idempotent**: a re-run migrates zero pages.
5. **Homepage notice** until the archive is deleted: path, size, date,
   plus "everything looks right → delete the archive" and "something
   is missing → restore steps" (linking `MIGRATION-2.0.md`).

Rollback: stop the server and run `ai-memory restore --from <archive>
--pre-migration-package --force` (blunt, no git knowledge needed; extracts
`wiki/`, `db/memory.sqlite`, `db/memory.sqlite-wal`, and `config.toml` while
skipping non-data entries from the full data-dir snapshot), or restore the
pre-migration git checkpoint + `reindex` (surgical).

### Repairs to already-migrated stores

A conformance bug found after a store migrated is repaired by an
idempotent startup pass, not by a new `WikiMigration`: a registered
migration name makes every older binary refuse the wiki
(`NewerWikiFormat`), a format-generation step a patch fix should not
force. The pass follows the
migration's no-churn rules (row in place, same version, `updated_at` and
`generated.at` untouched, body untouched, one git commit) and is a no-op
once the store is clean. `conform_frontmatter` applies the same repair,
so any later rewrite of an affected page (a restore, a hand edit, a
`reindex`) heals it too.

- **Copied `stale_after` values.** Older builds copied some `expires_at`
  values that OKF reads differently or rejects. On startup, `serve` repairs
  exact copies in the latest page and its file. A bare date becomes the
  end of that day in UTC. A time such as `2099-06-10T12:30:00-0300` becomes
  `2099-06-10T15:30:00Z`. The original `expires_at` and any separately
  authored `stale_after` stay unchanged.

## Reconcile-delete safety net (opt-in, #929)

The watcher's 300s reconcile pass only ever reindexes create/modify events by
default: a page whose file disappears from disk stays indexed until
`ai-memory delete-page` removes it explicitly. `[maintenance]
reconcile_tombstones_deleted_pages` (default `false`) opts into a background
safety net that closes that gap, designed to be safe even though it adds an
automatic mutation to a background loop:

- A page's file must be observed missing on **two consecutive** reconcile
  passes (not one) before anything happens, and the check is re-verified
  against the live filesystem immediately before acting.
- Only pages the walk could ever have returned are eligible. Files without
  a lowercase `.md` extension and temporary files named `.ai-memory-tmp.*`
  do not count toward the missing-page threshold. The walk also excludes
  `bootstrap.md`, `_meta.md`, and `_pending/` sidecars. A project
  whose walk hit `NotFound` (a vanished subdirectory, a whole project
  directory gone mid-pass) contributes no "missing" evidence for that pass.
  `sessions/*.md` pages are excluded too, for an unrelated reason: a
  same-workspace `move-session` re-home can leave a correct DB row with no
  file at its new scope (a separate, pre-existing bug in `move-session`'s
  file relocation, tracked as a follow-up and not fixed here). This mechanism
  is meant for OKF-imported content pages only.
- A circuit breaker refuses to act on a whole scope when more than `max(3,
  50%)` of its candidate pages look missing in one pass, OR when a
  non-partial walk finds nothing at all in a scope that has candidates. The
  latter catches the "directory exists but came back empty" mount-failure
  signature for scopes too small to ever trip the percentage math. Either
  shape is far more likely a walk/mount problem (an unmounted volume, a git
  checkout mid-walk) than genuine mass deletion, and is logged at `warn`.
- The action itself is a soft tombstone (`is_latest = 0` + `superseded_at`),
  the same row shape decay eviction already uses, and is picked up by the
  exact same aged-tombstone hard-delete sweep decay eviction uses
  (`hard_delete_after_days`, tier/pin-agnostic); it is NOT exempt from that
  sweep. The precise guarantee: **a reconcile tombstone is never itself
  destroyed while its chain has no successor; if the file returns, the new
  version re-links to the tombstoned chain instead of starting fresh, so
  nothing is orphaned for the 180-day sweep to destroy.** Concretely, a fresh
  write at a tombstoned path (`upsert_page_in_tx`) supersedes the tombstoned
  row via `supersedes` and clears its `superseded_at`, turning it into an
  ordinary, protected supersession-chain member. That is the same mechanism that
  already keeps normal edit history off that sweep. It also never dispatches
  the BLOCKING admission gate (nothing gets to refuse it, because this is a
  background safety net reacting to an already-vanished file, not a
  user-initiated delete) and never touches the filesystem (there is nothing
  to write; the file is already gone); it DOES fire-and-forget any
  non-blocking observer/mirror webhook on success, so a mirror learns about
  the tombstone instead of silently diverging. `restore-page` and the page's
  version history remain intact.
- With the flag off (the default), behavior is byte-identical to before this
  feature existed: nothing new is logged, and reconcile never mutates the
  store.

## Tests (each with a control that must fail on a broken build)

- Round-trip: page → OKF file on disk → parsed back identical.
- Conformance: every file in a migrated store has parseable
  frontmatter + non-empty `type`; bundle root carries `okf_version`.
- No-churn: page ids, version rows, and `updated_at` byte-identical
  across migration (control: a migration that supersedes pages fails).
- Idempotency: second run migrates zero pages.
- Backup gate: archive step broken → migration refuses to run.
- Homepage notice renders the recorded archive path and clears when
  the file is gone.
- Foreign OKF v0.2 and v0.3 bundles import into a project; `export-okf`
  emits an OKF v0.3 bundle (`okf_version: "0.3"`, preserving root `index.md`
  `title`, `description`, `license`, and `x-*` metadata) that a strict reader
  accepts (a non-conformant page or escaping path field fails the export).
  Unit and integration tests also cover `team:<id>` actor validation, dynamic
  `derive_trust_tier` currency (`verified.at >= generated.at` vs stale
  verifications), bare `YYYY-MM-DD` dates, and `superseded_by` / §6.2
  directory-relative path resolution with §12.1 v0.2 bundle-root fallback.
  Import has no dedicated command by design: the format is
  native, so unpacking a bundle's concept files into a project's wiki
  directory and letting the watcher (or `reindex`) ingest them IS the
  import path. Overwriting an already-imported concept file gets its new
  version embedded the same way a brand-new file does, with no manual
  `ai-memory embed` needed. Deleting one does not remove it from the index by
  default: the watcher only reconciles create/modify events, so a deleted
  concept file needs an explicit `ai-memory delete-page` unless the opt-in
  safety net above is enabled (#929).
- Retrieval regression: LongMemEval baseline re-run; no material drop.
