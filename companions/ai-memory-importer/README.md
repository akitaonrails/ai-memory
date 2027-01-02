# ai-memory-importer

Standalone optional companion for importing external memory corpora into a
running ai-memory server. This crate is deliberately isolated from the root
workspace: its `Cargo.toml` has its own `[workspace]`, uses only crates.io
dependencies, and is not included in root `cargo test --workspace`.

Prebuilt `ai-memory-importer-<platform>.tar.gz` archives (with `.sha256`
checksums) ship next to the server archives in each GitHub release for Linux
(`x86_64`, `aarch64`) and macOS (`aarch64`, `x86_64`), so a cron/timer host no
longer needs a Rust toolchain to follow upgrades. The importer must match the
server version — use the archive from the same release tag. Build from source
with `cargo build --release --manifest-path companions/ai-memory-importer/Cargo.toml`
only on platforms without a prebuilt asset.

## Supported sources

### OMC wiki directory

The original importer supports oh-my-claudecode / OMC flat Markdown wiki
directories. It reads only top-level `*.md` files, skips `index.md` and
`session-log-*` by default, and writes deterministic destination paths under
`omc/<slug>.md`. File names that share a slug because it drops their non-ASCII
letters get a digest suffix, `omc/<slug>-<hash>.md`.

When choosing a page title from the first `#` heading, both `omc-wiki` and
`agentmemory-vault` skip code blocks (including fences inside list items)
and raw HTML blocks such as comments and `<pre>`, as the server does. Those
lines remain in the page body. An explicit OMC frontmatter title takes precedence.

### Generic external conversations

`external-conversation` accepts one deliberately small interchange format from a
regular file (`--file <path>`) or bounded standard input (`--file -`):

```json
{
  "project": "my-project",
  "source": "openbot",
  "session_id": "exported-conversation-id",
  "started_at": "2026-12-02T10:00:00Z",
  "ended_at": "2026-12-02T10:05:00Z",
  "messages": [
    {
      "role": "user",
      "content": "What evidence supports this claim?",
      "occurred_at": "2026-12-02T10:00:05Z"
    },
    {
      "role": "assistant",
      "content": "The source supports only part of it.",
      "occurred_at": "2026-12-02T10:00:12Z"
    }
  ]
}
```

Roles are `system`, `user`, or `assistant`. `started_at`, `ended_at`, and
per-message `occurred_at` are optional RFC 3339 timestamps forwarded as
`occurred_at` on the corresponding `session-start`, message, and `session-end`
hook payloads. Product-specific OpenBot, ChatGPT, Claude Desktop, Markdown, or
other SQLite/export adapters intentionally stay outside this repository; they
only need to emit the generic envelope (for example, piping `sqlite3` / `jq`
output into `--file -` on a periodic timer for hookless desktop harnesses).

A message may also carry an optional `author`, the participant who wrote it
(for example `"author": "Ana Souza"` on a `user` message in a group chat). It
is a single line of at most 128 bytes with no control characters or Unicode
line/paragraph separators, and it goes through the same local scrub as the
content. The importer writes it as an `<author>: ` prefix on the message text,
so the stored observation and its title read
`Ana Souza: What evidence supports this claim?`. The author is display text
only: it is not an ai-memory user, not an auth principal, and not a page's
`author_id`. The prefix counts toward the message's size cap. A message
without `author` is sent exactly as before, so its ingest key is unchanged;
adding, changing or removing an author on an existing message gives that
message a new key, and a re-import stores it again.

The importer replays the conversation through ai-memory's public hook pipeline:
one `session-start`, the ordered messages, and one `session-end`. User messages
use the canonical `user-prompt` event. Assistant/system messages use the
validated `ai-memory-importer` extension vocabulary so their role and body stay
available to later consolidation. Events are delivered sequentially through
`/hook/batch` in chunks of up to 256 items with `session-end` last, preserving
order and waiting for the session page and SessionEnd effects to land. Pass
`--no-handoff` (`auto_handoff=0`) when importing historical archives that should
not create an automatic SessionEnd handoff; omit it for live/timer sync so each
new turn refreshes the session summary and supersedes any unclaimed auto-handoff
via `ReEnd`.

Imported sessions use the dedicated `agent=external-import` wire identity,
never a live `codex` or `claude-code` identity. Core's tolerant unknown-agent
boundary stores it in the closed `other` bucket, while the SessionStart
observation names `external:<source>` and assistant/system observations retain
extension provenance. A reader can therefore distinguish an explicit import
and its source without adding product-specific agent kinds to core.

### agentmemory

Two routes read what agentmemory exports. Both write through the MCP
`memory_write_page` tool with explicit `workspace` and `project`, every write
conditional: `create_only` for a page's first version and `expected_page_id`
for each later one. They refuse a server older than ai-memory 3.0, which would
ignore those arguments. The client performs the MCP initialization handshake,
so these routes work with both the default stateless transport and
`serve --http-stateful`. Pages land under `--dest-prefix` (default
`imported/agentmemory`), never under ai-memory's own `sessions/` or any other
reserved family.

`agentmemory-vault --dir <vault>` reads the Obsidian vault agentmemory's
Obsidian export writes: `memories/`, `lessons/`, `crystals/` and `sessions/`,
each page with YAML frontmatter and `[[id]]` wikilinks. The generated `MOC.md`
index is skipped. In prose, a wikilink to another imported page is rewritten to
its new path and a link to anything else becomes plain text. A full vault
path takes precedence over a shortcut. For example, `[[memories/team]]`
links to `memories/team.md` even when `memories/archive/team.md` also exists.
In a table, `[[beta\|Beta]]` keeps the escaped pipe so the link stays in one
cell. Rerunning the import repairs misdirected links and links reduced to
labels if the stored body, title, tags, kind and tier still match the
earlier output. The repair also stops if the page has extra metadata
besides the server's type, generation stamp and, on a multi-user server,
`last_modified_by`. Code blocks and inline
code spans stay literal, including examples inside lists and block quotes
and spans that cross line breaks. `--workspace` and `--project` name the one
destination.

`agentmemory-export --file <export.json> --mapping <mapping.json>` reads the
`ExportData` JSON file agentmemory's export command writes. It takes a file
only: the importer never contacts an agentmemory server and never handles its
credentials. The mapping file is required, because agentmemory names a
project by its directory basename and two repositories can share one:

```json
{
  "projects": {
    "api": {"workspace": "acme", "project": "acme-api"},
    "web": {"workspace": "acme", "project": "acme-web"}
  },
  "cwds": {
    "/home/me/other/api": {"workspace": "other", "project": "other-api"}
  },
  "unscoped": {"workspace": "acme", "project": "acme-misc"}
}
```

`cwds` matches a session's exact working directory and wins over `projects`;
records tied to that session (its summary, the memories that cite it) follow
it. `unscoped` receives records that name no project. A record the mapping
does not cover is listed in the dry run, and `--apply` refuses to run until the
mapping covers it.

| agentmemory record | ai-memory page | `kind` / `tier` |
| --- | --- | --- |
| memory (every version) | `memories/<first-version-id>.md` | `preference`, `decision` (architecture), `workflow`, `pattern`, `bug`, `fact` / `semantic`, or `procedural` for workflow and pattern |
| lesson | `lessons/<id>.md` | `lesson` / `semantic` |
| insight | `insights/<id>.md` | `insight` / `semantic` |
| semantic memory | `semantic/<id>.md` | `fact` / `semantic` |
| procedural memory | `procedural/<id>.md` | `procedure` / `procedural` |
| crystal | `crystals/<id>.md` | `crystal` / `episodic` |
| session and its summary | `sessions/<id>.md` | `session` / `episodic` |

The paths are relative to `--dest-prefix`. A memory's versions are written
oldest first to one path, each conditional on the one before, so ai-memory
keeps its own supersession chain. `forgetAfter` becomes `expires_at`, so an
expired memory is hidden from normal reads as soon as it lands. Concepts and
tags become page tags, after the `agentmemory-import` tag every page carries.
Related records become wikilinks (qualified with `workspace/project:` when the
target landed in another project), or plain ids when they were not imported.
Deleted lessons and insights are skipped.

Compressed observations are dropped by default; the session summaries carry
their value. `--replay-observations` replays each session's observations
through `/hook/batch` as one `external-import` session (`source_event`
`agentmemory-observation`, at most 254 per session), so the server sanitizer
applies a second time. In the manifest, each `hook_sessions` entry counts
all acknowledgments in `accepted_events`, including any events the server
dropped. Check `outcomes` to see how many it stored, recognized as replays,
or dropped. The CLI prints totals across sessions and warns about drops.
Older servers that send only a count leave `outcomes` absent.

Graph nodes and edges, actions, signals, routines,
sentinels, sketches, checkpoints, facets, access logs and any key a newer
export adds are not imported; the manifest counts each under `dropped`. An
export page whose `pagination.hasMore` is true needs `--allow-partial`.

Claude memory graph and Qdrant imports remain roadmap items; there are no code
stubs for them.

### claude-mem SQLite

`claude-mem --mapping <mapping.json>` reads the SQLite file named by
`--database <path>`. Without that flag, it looks for `claude-mem.db` where
claude-mem keeps it: in `CLAUDE_MEM_DATA_DIR`, else in the
`CLAUDE_MEM_DATA_DIR` that `~/.claude-mem/settings.json` names, else in
`~/.claude-mem`. A leading `~/` expands to the home directory
(`%USERPROFILE%` on Windows). Only that one value is read from the settings
file, which also holds claude-mem's API keys.
It imports only the model-produced observations and
session summaries. Raw tool calls and event payloads are never read.
Observation types `sensitive` and `security_alert` are skipped and counted
without copying their bodies into the manifest;
`security_note` is retained as an ai-memory `gotcha`.

The mapping format follows `agentmemory-export`: `projects` maps claude-mem's
project key, `cwds` can override it for schema generations that record
`sdk_sessions.cwd`, and `unscoped` is the optional fallback. A target contains
`workspace` and exactly one of `project` or stable `project_id`; the id form
selects an existing project without creating a same-name twin. Observation
pages land at `imported/claude-mem/<type>/<id>.md`; summaries use
`imported/claude-mem/session-summary/<id>.md`. The closed type set is
`decision`, `gotcha`, `security_note`, `feature`, `bugfix`, `change`,
`refactor`, and `discovery`. Unknown types are skipped and counted without
reading their bodies. `security_note` retains that source path and maps to the
`gotcha` kind; the five change/discovery types map to `fact` while retaining
their source type in the path. claude-mem stores an observation's facts and
file lists, and a summary's file lists, as JSON arrays; each becomes a bullet
list, file paths in code spans, and an empty list adds no section. A value
that is not such an array is kept as written.

The importer opens the source read-only and uses SQLite's backup API to take a
WAL-consistent private snapshot before inspection. It refuses a symlink or a
source whose identity changes during the snapshot. Live databases are
recognized from `schema_versions` and their actual `PRAGMA table_info`
columns: the legacy text and structured observation families are supported,
as are both the pre-v17 `sdk_session_id` and current `memory_session_id`
relationships. Mixed or incomplete layouts fail closed with a schema
diagnostic. A
source is capped at 2 GiB, each source text field at 1 MiB, and each supported
table at 100,000 rows. SQLite cells are capped at 8 MiB before allocation,
each final page stays within the 64,000-character exact-read ceiling, and all
planned page bodies together are capped at 512 MiB.

```bash
# Plan only; add --show-body for review.
ai-memory-importer claude-mem --mapping mapping.json

# Apply with a durable resume/conflict manifest.
ai-memory-importer claude-mem --mapping mapping.json \
  --apply --manifest-out claude-mem-import.json
```

### Local documents

`document --file <path>` extracts one explicitly selected local document into
one attributed page under `imported/documents/`. Supported inputs are UTF-8
text and Markdown, text-layer PDF, DOCX, PPTX (including speaker notes), XLSX,
WebVTT, and SRT. CSV and TSV are imported as text so their original delimiters
remain visible. Legacy XLS, XLSB, and ODS files must first be exported as XLSX
or delimiter-separated text.

The page records the source file's basename, format, SHA-256 digest, and
extractor version, followed by sanitized text. Its path includes the full
source digest, and its last line carries a deterministic provenance marker.
A rerun therefore performs no duplicate write. If another page already owns
that path, the import refuses to replace it. The rerun compares the whole
stored page, read through `memory_read_page`, which returns at most 64,000
characters of a body; a page longer than that cannot be compared, so its
rerun fails with that reason instead of being reported as present.

A rerun also stops when the page is an import of the same file whose text
differs from what the run would write. This happens when the server redacted
something in the text, when an older importer release redacted differently, when
`--title` changed, or when someone edited the page. Nothing is replaced and
nothing is lost: the document is already imported, and you can leave the page
as it is. To write it again, delete the page with the `ai-memory delete-page`
command the error prints and rerun the import. A document the server redacts
stops every later rerun this way.

This is text extraction, not a media pipeline. Image-only PDFs need OCR before
import. Images, raw audio/video, and proprietary media transcription are not
supported; provide a completed VTT or SRT transcript instead. The original
opaque file is never uploaded or stored in ai-memory. DOCX text marked hidden
by formatting may still be extracted; deleted revisions and field instructions
are excluded. Review `--show-body` before every live import of a document whose
visibility rules matter.

DOCX and PPTX extraction preserves explicit run-level line breaks, including
DOCX carriage returns and formatted PPTX breaks. Both ordinary and
positional DOCX tabs become tab characters. Paired XML start/end tags and
self-closing tags produce the same separators.
Paragraph tab-stop definitions are formatting and do not insert text.
In DOCX and PPTX tables, a blank cell keeps its tab separator before
the next value, including when the cell itself is self-closing or the
cell contains an empty paragraph. This also applies to the first row
when a document or slide starts with a table. Paragraphs and line breaks
within cells containing text are preserved.
If Word omits up to 32 cells at the start of a row (`w:gridBefore`),
the importer inserts a tab for each omitted column. Larger gaps are ignored.
A horizontally merged DOCX cell (`w:gridSpan`) keeps a separator for
each column it spans, so the next value stays in its column. As with
XLSX gaps, a span covering more than 32 extra columns keeps a single
separator.
PPTX speaker notes omit automatically generated slide numbers.
When a DOCX or PPTX file stores several versions of a text box in
`mc:AlternateContent`, the importer keeps the first version with text.
This avoids duplicate paragraphs and preserves the fallback text when
the first version is a picture.

For DOCX text with ruby annotations, the importer keeps the base text and
omits the pronunciation guides so words remain searchable.

XLSX extraction reads the base cell text and omits pronunciation annotations.
Carriage returns in shared strings, inline strings and cached formula text
become spaces like other line breaks. A cell containing the literal text
`_x000D_` keeps it when the workbook escapes the leading underscore.
A blank cell that the workbook omitted stays in its column when the gap is
at most 32 columns, so a later value remains under its header. A wider jump
keeps a single separator and is not expanded into the empty rectangle.
Cells without an explicit address occupy the next column, starting at A in
each row.
A gap in row numbers leaves one blank line between groups of rows, even
when the workbook omits all the empty rows. An explicit empty row keeps the
same spacing whether its XML tag is paired or self-closing.
A boolean cell reads as `TRUE` or `FALSE`, as the spreadsheet shows it.
A date or time cell reads as `2026-12-25`, `2026-12-25 14:30:00` or `14:30:00`,
whatever date format the sheet uses. Month and time formats such as
`mmm hh:mm` and `mm hh:mm` keep the full date and time. In `hh:mm` and
`mm:ss`, `mm` means minutes. Those formats and the time markers `AM/PM`
and `A/P` on their own yield just the time.
Date-only cells keep the calendar day
even when a hidden time would round up to midnight; only a value within half a
millisecond of midnight counts as the next day. Cells that display the
time still round to the nearest second. Durations count past 24 hours. Dates before
March 1900 stay the numbers the file stores, because spreadsheet applications
disagree about them.
A shared-string cell with no value stays blank in its column. A nonempty
index must still point to an entry in the shared-string table.
The importer accepts the Open XML SDK's unnumbered `xl/worksheets/sheet.xml`
part alongside numbered worksheet parts.

XLSX worksheet and PPTX slide relationship IDs accept any prefix bound to the
Office relationship namespace, including the Transitional and Strict variants.
PPTX imports follow the presentation's slide order when the deck contains
PowerPoint sections. They accept the Open XML SDK's unnumbered
`ppt/slides/slide.xml` and `ppt/notesSlides/notesSlide.xml` alongside numbered
slide and notes parts. Visible slide numbers stay in the extracted text.
A deck whose only text is automatically generated slide numbers still
needs OCR before import.

VTT/SRT files accept LF, CRLF, or CR line endings and any number of blank lines
between cues. WebVTT skips comments, styles, and regions. When the next line
contains cue timings, even `NOTE`, `STYLE`, and `REGION` are cue identifiers
and the importer keeps the spoken text.
For WebVTT ruby annotations, the importer keeps the base text and skips
the pronunciation in `<rt>` so words remain searchable.
WebVTT character references such as `&amp;` and `&#233;` are
decoded once before sanitization. Escaped tags remain literal text, and SRT
character references retain their original spelling.
The importer removes inline timestamps from WebVTT cues. In SRT it keeps
literal times such as `<12:15>` and drops strikethrough tags (`<s>` or `<S>`)
while keeping the words between them.
SRT position and style blocks that start with `{\`, such as `{\an8}` and
`{\i1}`, are dropped; other text in braces stays in the transcript.

## Safety contract

- Default mode is dry-run; live mode requires `--apply`.
- Live mode requires explicit `--workspace`, `--project`, and
  `--manifest-out <path>`.
- The OMC wiki route writes only through `POST /admin/write-page`. No route
  opens ai-memory SQLite or wiki files directly or deletes pages.
- The destination workspace/project must already exist unless
  `--create-destination` is passed.
- The OMC route checks for existing projects and pages through `/api/v1`, so
  the server must run with `--enable-api` (or `--enable-web`). Without it,
  every `/api/v1` path answers a bare `404`, and the import stops before
  writing rather than treating every page as absent.
- Existing OMC destination pages abort the import unless `--overwrite` is
  passed. The importer also re-checks each page immediately before writing.
  This is best-effort protection: a concurrent writer could still race between
  the check and `/admin/write-page`, so avoid running competing import/write jobs
  into the same destination.
- The OMC route stops on the first live-write error and updates the manifest
  with completed writes and the failed checkpoint.
- Path handling fails closed: absolute paths, `..`, unsafe destination paths,
  and reserved/internal destination prefixes are rejected, as is a path
  component the server refuses as a Windows device name (`aux.md`, `CON.md`,
  `com1.md`, …). Duplicate generated destination paths abort planning.
- Each OMC page is read with a 2 MiB cap; a larger page aborts planning with an
  error naming the file.
- Dry-run output does not print full page bodies unless `--show-body` is passed.
- The OMC route maps only endpoint-supported metadata: `title`, `kind`, `tier`,
  `tags`, `pinned`, and `body`. Unknown frontmatter is ignored.
- OMC and agentmemory vault imports read LF and CRLF frontmatter delimiters
  even when the two delimiters use different line endings.
- Manifests use randomized private temporary files in the destination directory,
  sync their contents, and atomically replace the previous manifest. Choose a
  manifest path separate from every imported source page, source file, and
  mapping file.
- The bearer token resolves, first non-empty winning: `AI_MEMORY_AUTH_TOKEN`,
  then `--auth-token-file <PATH>`, then `<--data-dir>/auth-tokens/default` (the
  CLI's stored root credential). A timer host that already ran `ai-memory init`
  / `auth enable` can point `--data-dir` at its install instead of exporting the
  token by hand. The token value itself is never a CLI argument. An explicit
  `--auth-token-file` that is missing or empty is an error; an absent default
  data-dir token simply falls through to an anonymous request.
- External conversations are fully parsed, schema-checked, bounded, and
  sanitized before any manifest or HTTP request is created. Unknown fields,
  roles, and malformed or control-character timestamps fail closed. Limits are
  2 MiB per file (or `--file -` stdin stream), 1,000 messages, and 1 MiB total
  message content. Oversized individual messages are UTF-8-safely truncated to
  the same durable hook caps: 16 KiB for user prompts and 2,000 bytes for
  extension messages. The dry-run and manifest report the truncation count.
- Conversation bodies receive client-side credential redaction before replay
  and then cross ai-memory's normal server sanitizer as a second boundary.
  The [shared private privacy helpers](../ai-memory-client) scrub nested values
  before event hashes, previews, manifests and delivery. Sensitive native source
  identities and timestamps are refused before deriving an imported session ID
  or writing a manifest. Valid native session strings are preserved exactly.
  UTF-8 byte caps keep complete redaction markers, and numeric token metrics use
  an exact 11-name allowlist. Body provenance remains untrusted and cannot
  supply actor or destination authority.
- Stable session IDs derive from `(workspace, project, source, session_id)`.
  Each replay event has a deterministic `ingest_key` over
  `(session_id, index, role, sanitized_content)` (excluding `occurred_at` and
  `ended_at`). The importer sends `ingest_retain=1`, so the server keeps each
  event's key for the imported session's lifetime instead of sweeping it on the
  ordinary 30-day key TTL. A timer may rerun the same source indefinitely:
  unchanged events stay deduplicated and only new messages are written. Keys
  written by an older importer are upgraded to retained in place on the first
  re-import, so upgrading does not re-duplicate the transcript. The key also changes
  when an importer release redacts a message differently. Importing a
  conversation again that 3.7.5 or older imported stores a second copy of each
  message holding a credential shape that release missed, such as
  `DB_PASSWORD=…`; its other messages are recognized. The second copy is
  redacted like the first, and later reruns are recognized. New messages rotate
  the terminal `session-end` key so the server runs `ReEnd` to refresh the
  session summary and supersede any prior unclaimed auto-handoff.
- A live conversation import delivers ordered `/hook/batch` chunks of up to 256
  events with `session-end` last (`--no-handoff` appends `auto_handoff=0` when
  automatic handoffs are unwanted). If the server accepts only a prefix, the
  manifest is marked failed with its accepted count. Rerun the same source
  while its accepted event keys are still retained to resume via the stable
  keys.
- There is no inbox or watch-folder mode. Import is an explicit one-shot
  operation.

The agentmemory routes keep the same dry-run default, `--apply` plus
`--manifest-out`, auth and path rules, with these differences:

- Writes use MCP `memory_write_page` only, each conditional, so the server
  refuses a page that appears or changes after the version read. A resume
  accepts an existing page only when its complete body matches a planned
  version; a different body stops the run and names the page.
- `--dest-prefix` must be relative and portable. `..`, absolute paths, a
  Windows drive, and a first segment that is reserved (`sessions`,
  `session-logs`, `procedures`, `decisions`, `gotchas`, `profile`) or starts
  with `_` or `.` are refused. Every planned path is checked to stay under the
  prefix, and two records that map to one path abort the plan.
  Each session can have at most one summary. If two summaries share a
  `sessionId`, resolve the duplicate in the export before importing.
- Vault folders and entries that are symlinks are refused; hidden entries and
  non-Markdown files are skipped and counted. Pages are capped at 1 MiB each
  and 100,000 per vault; an export file at 256 MiB.
- Every page and replayed observation is redacted client-side before the plan,
  the manifest or any request exists. Record ids that look like credentials
  are refused.
- Each record has a stable ingest key, a UUIDv5 of its agentmemory id, written
  on the page's last line. A rerun compares the entire sanitized planned body,
  including that line, with the page the server already holds before skipping
  it. `memory_read_page` returns at most 64,000 characters of a body, so a
  longer page cannot be compared and stops the run with that reason. Editing the body while keeping its attribution footer therefore cannot
  authorize a later imported version to replace the edit. Server-side
  sanitation that changes the body also stops automatic resumption. This
  comparison covers the body, not frontmatter-only edits; a later imported
  version still applies its planned metadata. An identical interrupted import
  resumes without duplicates and a finished one writes nothing. The manifest
  records each version as `written`, `present` (already there) or `failed`.
- Without `--create-destination`, every destination must already exist; the
  check is a read, which never creates a scope.

The claude-mem route submits bounded atomic page batches. A failed precondition
or rejected page changes none of that batch; successful batches create one
wiki checkpoint rather than one per page. It therefore requires a server that
advertises `memory_write_pages_batch`; the older agentmemory routes retain
their ai-memory 3.0 compatibility. The claude-mem manifest contains source
ids, destinations, counts, and hashes, but never imported bodies or skipped
sensitive/security bodies. Each imported page carries a deterministic
source-row key, while resume authority still requires an exact full-body
match; retaining the footer on an edited page does not permit overwrite. The
one other body a rerun accepts is the exact body the 3.4.0 importer planned for
the same row, with the lists copied as text: the rerun writes the current
layout over it, and the old version stays in the page's history.

The document route adds these boundaries:

- It accepts one explicit regular file on Unix, refuses a final-component
  symlink, opens with `O_NOFOLLOW`, and verifies the opened inode. The source
  is capped at 32 MiB.
  Document import currently fails closed on native Windows; use WSL2 until
  equivalent handle identity checks are implemented.
- Office ZIP containers are preflighted before extraction: at most 4,096
  entries, 16 MiB per entry, and 64 MiB claimed expanded size. XLSX extraction
  streams at most 64 sheets and 100,000 actual cells without materializing the
  worksheet's coordinate rectangle. PDF extraction is capped at 2,000 pages
  and 16 MiB of decompressed stream data per load/extraction operation.
- Working extracted text is capped at 2 MiB. The stored body is UTF-8-safely
  truncated to 1 MiB with an explicit marker, then passed through the shared
  client-side credential sanitizer before a manifest or request is created.
- Live writes use MCP `memory_write_page` with `create_only`. The server must
  support conditional writes, and a conflicting page counts as the same import
  only when its complete body equals the current sanitized plan. A provenance
  marker alone is never trusted. No document content grants authority or
  changes the destination scope. If reading the existing page fails, the
  manifest marks verification failed and a rerun can check the page again.

## Usage

Dry-run with a summary:

```bash
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  omc-wiki --dir /path/to/omc/wiki --workspace default --project my-project
```

Dry-run with a manifest:

```bash
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  omc-wiki --dir /path/to/omc/wiki --workspace default --project my-project \
  --manifest-out /tmp/omc-import-manifest.json
```

Live import:

```bash
AI_MEMORY_AUTH_TOKEN=... \
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  omc-wiki --dir /path/to/omc/wiki --workspace default --project my-project \
  --apply --manifest-out /tmp/omc-import-manifest.json
```

Options:

- `--server-url URL`: ai-memory server URL; defaults to
  `http://127.0.0.1:49374`, or `AI_MEMORY_SERVER_URL` when set. A URL path is
  treated as the base path.
- `--auth-token-file PATH`: read the bearer from this file instead of
  `AI_MEMORY_AUTH_TOKEN`.
- `--data-dir PATH`: ai-memory data directory; its `auth-tokens/default` file
  is used when no token is given another way. These two flags are shared by
  every import subcommand.
- `--create-destination`: allow `/admin/write-page` to auto-create the
  workspace/project after the read preflight fails.
- `--overwrite`: replace existing destination pages.
- `--include-session-logs`: include `session-log-*` pages.
- `--show-body`: print full page bodies during dry-run.
- `--pinned`: pin all imported pages.

## Document usage

Dry-run one document (the default):

```bash
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  document --file /path/to/report.pdf \
  --workspace default --project my-project
```

Review the sanitized extracted page body with `--show-body` before applying it,
especially for DOCX files that may contain text hidden by formatting:

```bash
AI_MEMORY_AUTH_TOKEN=... \
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  document --file /path/to/report.pdf \
  --workspace default --project my-project \
  --apply --manifest-out /tmp/document-import-manifest.json
```

Use `--title` to override the displayed title and `--dest-prefix` to select a
different non-reserved imported-page family. The destination must already
exist unless `--create-destination` is passed.

## External conversation usage

Dry-run (the default):

```bash
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  external-conversation --file /path/to/conversation.json \
  --workspace default
```

Show the sanitized event bodies in the dry-run:

```bash
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  external-conversation --file /path/to/conversation.json \
  --workspace default --show-body
```

Live replay (from file or `--file -` stdin, optional `--no-handoff`):

```bash
AI_MEMORY_AUTH_TOKEN=... \
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  external-conversation --file /path/to/conversation.json \
  --workspace default --apply \
  --manifest-out /tmp/conversation-import-manifest.json
```

The envelope's `project` and the CLI's `--workspace` are both explicit, and
`--manifest-out <path>` remains required with `--apply` even when reading JSON
from `--file -`. The destination must already exist unless `--create-destination`
is passed. Pass `--no-handoff` to suppress automatic SessionEnd handoff creation
for historical backfills. Pass `--no-consolidate` (`consolidate=0`) on a timer
that re-imports a growing conversation so the server does not requeue LLM
consolidation of the whole session on every run; run once without it to
consolidate the final transcript.

## agentmemory usage

```bash
# Obsidian vault: dry run, then apply.
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  agentmemory-vault --dir ~/.agentmemory/vault --workspace default --project my-project
AI_MEMORY_AUTH_TOKEN=... \
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  agentmemory-vault --dir ~/.agentmemory/vault --workspace default --project my-project \
  --apply --manifest-out /tmp/agentmemory-vault-manifest.json

# ExportData JSON: dry run (lists unmapped projects and dropped counts), then apply.
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  agentmemory-export --file agentmemory-export.json --mapping mapping.json
AI_MEMORY_AUTH_TOKEN=... \
cargo run --manifest-path companions/ai-memory-importer/Cargo.toml -- \
  agentmemory-export --file agentmemory-export.json --mapping mapping.json \
  --apply --manifest-out /tmp/agentmemory-export-manifest.json
```

Options shared by both: `--dest-prefix`, `--server-url`, `--create-destination`
and `--show-body`. `agentmemory-export` adds `--replay-observations` and
`--allow-partial`.

## Validation

Run these from the repository root:

```bash
cargo fmt --check --manifest-path companions/ai-memory-importer/Cargo.toml
cargo test --manifest-path companions/ai-memory-importer/Cargo.toml
cargo clippy --manifest-path companions/ai-memory-importer/Cargo.toml --all-targets -- -D warnings
```

The agentmemory end-to-end tests start a real `ai-memory serve` in a
temporary data directory when `AI_MEMORY_IMPORTER_E2E_BIN` names the binary
(CI sets it); without it they report a skip:

```bash
cargo build --bin ai-memory
AI_MEMORY_IMPORTER_E2E_BIN="$PWD/target/debug/ai-memory" \
  cargo test --manifest-path companions/ai-memory-importer/Cargo.toml e2e
```

Root hygiene checks remain separate:

```bash
cargo fmt --check
git diff --check
```

## Roadmap

- Claude Code memory graph export import.
- Qdrant collection import with user-supplied schema mapping.
- Optional deterministic normalization passes after OMC import is stable.
