# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

This file holds the current major line. Earlier lines are archived per major
version in [`docs/changelog/`](docs/changelog/):
[2.x](docs/changelog/2.x.md), [1.x](docs/changelog/1.x.md) and [0.x](docs/changelog/0.x.md).

## [Unreleased]

### Added

- Added `include_body=false` to `memory_message_list` and `GET /messages`, and
  `ai-memory message list --omit-body`, to list pending mail without bodies and
  evidence. Each entry carries `body_chars` and, when it has evidence,
  `evidence_chars` instead. The same messages are listed in the same order, and
  `memory_message_pop` still returns the body. The TypeScript SDK adds
  `messages.listSummaries`. (#3551)
- Added `[run] jail_bearer_token_file` to configure a dedicated
  least-privilege bearer token file (for example an `aim_` API key) that
  `ai-memory run` injects as `AI_MEMORY_AUTH_TOKEN` when re-execing inside
  `ai-jail` (explicit `--jail` or an accepted `--yolo` jail offer), removing
  the need for a shell wrapper while keeping `[auth].bearer_token_file` for
  admin commands and unjailed sessions. Relative paths resolve against the data
  dir like `[auth].bearer_token_file`. Explicit `AI_MEMORY_AUTH_TOKEN` always
  wins, `AI_MEMORY_SERVER_URL` from the environment disables it so the key is
  never sent to another server, and launches fail closed if the file is
  missing/blank, points to `[auth].bearer_token_file`, or holds the same
  secret as `[auth]` (#3518).
- Added `consolidate-backfill` to preview existing rule-based session
  summaries and queue selected IDs for LLM consolidation. (#3388)
- Added Turkish FTS5 retrieval and hook heuristics: fold Turkish dotted `'İ'`
  (`i\u{0307}`) in `FtsStopwords`, expand literal `'ı'` query terms with
  dotless/dotted variants, add opt-in `[search.fts] turkish_fold`
  (`AI_MEMORY_SEARCH__FTS__TURKISH_FOLD`, default `false`) for zero-migration
  ASCII-to-Turkish query matching, and recognize Turkish session-recall
  prompts and acknowledgment phrases. (#3428)
- Added Turkish (`tr`) interface language across the CLI, help, diagnostics,
  and built-in web UI (`crates/ai-memory-core/locales/tr/`, 5 Fluent catalogs
  covering all 3,524 messages), with regional tag folding (`tr-*`), web
  selector option (`Türkçe`), and Turkish confirmation/refusal words
  (`e`/`evet`, `h`/`hayır`/`hayir`/`iptal`). (#3429)
- Added `[run] launch_probe_timeout_ms` (env
  `AI_MEMORY_RUN_LAUNCH_PROBE_TIMEOUT_MS`) to set how long a managed launch
  waits for the server's `/healthz` answer. The default stays 2000 ms; 100 to
  30000 is accepted. (#3338)
- Added `[run] launch_probe_retries` (env `AI_MEMORY_RUN_LAUNCH_PROBE_RETRIES`)
  to retry a managed launch's `/healthz` probe up to twice after it gets no
  answer, waiting 100 ms and then 200 ms. The default is 0. Any HTTP answer
  ends the retries, and the request that opens the workstream is never
  retried. (#3347)
- Added `ai-memory recover --strict` for scripts that retire ephemeral machines.
  It exits with status 1 if the server is unreachable or recovery leaves errors
  or pending work. The JSON report and default exit codes are unchanged.
  (#3308)
- Added `AI_MEMORY_HOOK_EPHEMERAL_DRAIN=1` for workers that kill background
  processes when a native hook exits. At turn and session end the hook now
  spends up to 750 ms trying to deliver queued events before it returns.
  Other hooks keep their usual delivery behavior. (#3309)
- Added a native Windows on Arm build. Releases publish
  `ai-memory-windows-aarch64.zip`, built and smoke-tested on GitHub's
  `windows-11-arm` runner and under the same signing policy as the x86_64 zip.
  `install.ps1` installs it on ARM64 machines, falling back to the emulated
  x86_64 build for a pinned version before 3.9.0. `ai-memory upgrade` selects
  it, and the Scoop manifest gains an `arm64` entry. The Windows test workflow
  also runs on `windows-11-arm`. `docs/windows.md` explains how to move an
  emulated x86_64 install to the native build. (#3139)
- Added `ai-memory redact --rescrub` (`POST /admin/redact`), which applies the
  server's current sanitizer rules to text already stored, so a credential
  captured before a rule existed can be removed without deleting the page,
  session or project that holds it. It previews by default, listing counts per
  table, redaction kinds, ids and paths but never the value, and rewrites only
  with `--confirm`. It covers every stored text column (a schema test fails on
  a new one that is neither covered nor excluded with a reason), every page
  version, hook event ledgers and pending proposal files: live pages get a new
  version through the wiki, older versions are redacted in place.
  `--value-stdin` also removes one exact value no rule matches, as typed,
  JSON-escaped or percent-encoded, and in the lowercased copies kept by query
  signals and entity names. It is read from a pipe, never echoed, logged
  or audited, and needs the root bearer on every install. Each applied run
  writes one audit-log row. After an apply the command scans again and exits 3
  while a copy may remain: matches left, a page path or project name that holds
  the value, wiki git history (contents, file names and commit messages),
  managed-run transcript segments, or old bytes in the database file from a
  redaction, a purge, a page delete or a retention sweep (migration V132 counts
  those of a store upgraded with data as owed once). Those bytes are
  reported by every later run until `--compact`, or another
  compaction, removes them. Root-only on a multi-user
  server; see `docs/lifecycle-ops.md`. (#3279, #3525, #3527)
- Added a truncation report to `message send` and `POST /messages/send`.
  When the server shortens the body, subject or evidence, the sender now
  sees the original and stored character counts for each affected field. (#2411, #3210)
- Added opt-in OAuth 2.1 sign-in for the remote `/mcp` endpoint, enabled with
  `serve --enable-oauth` (`AI_MEMORY_ENABLE_OAUTH`) and configured with
  `[auth] oauth.issuer` and `oauth.client_origins`. Hosted clients such as
  claude.ai connect each member as their own database user, signing in with a
  username and password or one of their own `aim_` keys. Tokens are
  User-level, valid only on `/mcp`, stored as hashes, and end with the
  credential they came from. (#2950)
- Added `GET /scope`, a read-only route that names the project a capture with
  the same parameters is stored in, with its workspace and ids. It takes the
  `/handoff` query and the same bearer, reads it as the capture does, creates
  nothing, answers `404` for a scope no capture has opened yet, `400` for
  marker aliases the capture would drop, and `403` without naming the project
  when the caller cannot read it. (#3144)
- Added `kind`, `tier`, `pathPrefix` and `tag` to the TypeScript SDK's
  `api.search` and `api.searchExplain` for one or more projects. The server
  applies the filters before ranking and limiting results. (#2492, #3209)
- Added a pause of queued session consolidation when no LLM provider can
  answer and at least one is out of service: the connection cannot be opened,
  or a gateway answers `503` with `Retry-After` and the error type
  `llm_unavailable`. A fallback chain that was down for a moment used to end
  the session's consolidation at the first failure. The queue now waits, tries
  again by itself, and spends one attempt per outage, except when a model may
  have received the request: then every try is spent. A single provider that
  refuses connections uses this pause too, instead of the per-session backoff.
  `[consolidation] outage_pause_initial_secs` (default `60`) sets the first
  pause, which doubles up to `outage_pause_max_secs` (default `600`); `0` in
  either key turns it off. (#3254)
- Added a way to rename an API key without changing its secret. With
  `serve --enable-self-service-keys`, a signed-in user renames their own active
  keys with `PATCH /management/v1/credentials/{id}`; the root bearer renames
  any active key with `ai-memory api-key rename <id> --label <label>` or
  `PATCH /admin/api-credentials/{id}`. The `/manage` console has a rename form
  on both key lists. The label is trimmed and must be 1 to 128 characters.
  (#3257)
- Added Simplified Chinese (`zh-CN`) as an interface language for the web UI
  and human CLI output. Select it with `--language zh-CN`,
  `AI_MEMORY_LANGUAGE=zh-CN`, `language = "zh-CN"` in `config.toml` or the web
  language selector. Browser and locale tags `zh`, `zh-CN`, `zh-SG`, `zh-MY` and
  `zh-Hans` get it. Traditional Chinese tags (`zh-TW`, `zh-HK`, `zh-Hant`) do
  not, even when the browser adds a bare `zh` after them. Confirmation prompts
  now also accept `是`, and the `--yolo` warning also declines `否`, `不` and
  `取消`. The `doctor` agent table now measures text in terminal columns, so
  Chinese text no longer misaligns it. The bundled web guides stay in English
  under `zh-CN`. (#3076, refs #2567)
- Added `gemini_decisions_model` (env `AI_MEMORY_GEMINI_DECISIONS_MODEL`) to
  choose the model the direct `reranker = "gemini-decisions"` sends to Google,
  such as `gemini-decision-2`, without a `[rerank_endpoint]` table pointing at
  Google's own URL. Unset keeps `gemini-decision-1`. A blank value or one with
  characters no model ID uses refuses startup. With `[rerank_endpoint]`,
  `rerank_endpoint.model` is still sent and the new key is ignored with a
  startup warning, as it is under the other rerankers. Google asks to re-tune
  thresholds when switching models, so re-tune `min_relevance` too. (#3422)
- Added `reasoning_effort` to `[llm.<task>]` profiles (env
  `AI_MEMORY_LLM__<TASK>__REASONING_EFFORT`) and to each `[[llm_fallbacks]]` and
  `[[llm.<task>.fallbacks]]` entry, so one task, such as `query_answer`, can
  think less than the others without switching model. Each candidate sends its
  own value, else its task's, else `llm_reasoning_effort`. Without the new key
  nothing changes. (#3424)
- Added `gemini_decisions_fallback_api_key_envs`, names of environment
  variables holding fallback API keys for `reranker = "gemini-decisions"`, on
  the direct path and through a `[rerank_endpoint]` gateway. Every search
  starts with the primary key (`GEMINI_API_KEY`, `GOOGLE_API_KEY` or
  `rerank_endpoint.api_key_env`); when that key fails in a way another key can
  answer, the same search moves to the next listed key, under the rules of
  `embedding_fallback_api_key_envs`. A bad request, a rejected key, an outage
  or a timeout still ends the search at once and keeps the fused order. A
  listed variable that is unset stops `serve`. Empty, the default, changes
  nothing. (#3559)
- Added AtomCode as an MCP-only client: `install-mcp --client atomcode` merges
  the server into `$ATOMCODE_HOME/mcp.json` (default `~/.atomcode/mcp.json`),
  and `uninstall` removes it. The Docker wrappers forward `ATOMCODE_HOME`.
  (#3291)

### Changed

- Updated the CLI's TOML editor to `toml_edit` 0.25. The Codex and Grok
  installers still require TOML 1.0 to avoid dropping comments inside
  multiline inline tables when rewriting `mcp_servers`. (#3126, #3211)
- The web mailbox lists a project's message history from an index instead of
  sorting every message on each page. Migration V131 adds one index for each
  side of the mailbox. (#3249)
- Updated the MCP SDK to rmcp 3.16. The HTTP transport now rejects requests
  that repeat the `MCP-Protocol-Version` or `Mcp-Session-Id` header, a stateful
  session that no longer exists answers `DELETE` with 404, and
  `/admin/activity/by-client` records stateless 2026-07-28 clients under the
  `clientInfo` name they send with each request. (#3135)
- The Docker image now runs on `gcr.io/distroless/cc-debian12` instead of
  `debian:bookworm-slim`. It no longer ships a shell, coreutils, `apt` or
  `perl-base`, the required Debian packages behind most of the CVEs scanners
  reported against the image. The server still runs as UID 1000 under `tini`,
  existing volumes need no migration, and the built-in healthcheck is
  unchanged. A Compose file whose healthcheck uses `sh`, `curl` or `wget`, or
  whose entrypoint wraps the server in `sh -c`, must call `ai-memory` directly,
  and `docker exec` can no longer run `sh`, `ls` or `cat` in the
  container (see `docs/deploy.md`, "The runtime image"). The Docker wrapper now
  reads the volume's bearer token with `docker cp` instead of a shell in the
  image. An older wrapper shows no error but cannot refresh that token: it
  keeps the host copy it already has, and on a machine without one its hooks
  are rejected with 401. Update the wrapper with the image: `ai-memory
  upgrade` on Linux and macOS (it replaces the wrapper first); on Windows,
  re-run the wrapper install block in `docs/windows.md` (Scenario B), then
  `ai-memory upgrade` and `ai-memory install-hooks --agent <agent> --apply`.
  (#3124)
- Changed startup to keep the stored vectors when `embedding_model` moves
  from `gemini-embedding-2-preview` to `gemini-embedding-2`; they were
  previously treated as stale and re-embedded. Google retired the preview
  name on November 6, 2026, routed its requests to `gemini-embedding-2`, and
  documented the two as the same embedding space
  ([model page](https://aistudio.google.com/docs/models/gemini-embedding-2-preview)).
  With the new name configured, the server now relabels vectors stored under
  the preview name (same provider and dimension) at startup, in one
  transaction, and logs how many it moved, so nothing is re-embedded. A store
  that an older release already partly re-embedded under the new name
  converges the same way. Added a startup warning, while the preview name is
  still configured, that names its replacement. (#3420)

### Fixed

- `ai-memory finalize-session` and managed `ai-memory run` exit finalization
  for hookless harnesses (such as Antigravity, Kiro and Command Code) now work
  with a normal API key on a multi-user server. They used to return 403 because
  they called the root-only `GET /admin/open-sessions` route. The new
  `GET /open-sessions` route behind the machine bearer middleware applies
  per-project read grants, private-profile isolation and owner filtering while
  keeping `all_owners=true` root-only once operators are distinguished. The CLI
  falls back to `GET /admin/open-sessions` only when an older server has no
  `/open-sessions` route, and `/admin/open-sessions` stays root-only (#3520).

- Sped up `ai-memory purge-session` and its preview on large stores. Migration
  V133 adds an index, so neither reads the text of every transcript event while
  other writes wait. (#3364)

- `ai-memory purge-session` now also removes the messages the session sent and
  the transcript that `ai-memory run` imported for it. It used to leave both.
  The preview, the report, the CLI line, the web console and the TypeScript SDK
  count them, along with the transcript events a purge has to leave because
  another project or another operator's run imported them. A purge is refused with `409` while a managed run holds the
  session, and a later sync of a purged session stores nothing. A message that
  another project has not read yet is deleted too. (#3279)

- Fixed the TypeScript SDK's `api.search` and `api.searchExplain` treating
  `null` filters and limits as the string `"null"` on GET requests. JavaScript
  callers can now omit these values with `null` on every search path. (#3278)

- The Hermes plugin now recalls and briefs from the project the server stored
  the session in. A second checkout declaring the same `identity`, or one using
  `identity_style = "host_path"`, read a project named after its own folder,
  and so did a session in a repository subdirectory, while the server stored
  them in the first checkout's or the root's project. Against a server without
  `GET /scope` the plugin keeps the project it resolved itself. (#3144)

- Sped up raw observation searches when no wiki page matches. Both the
  primary and CJK indexes now skip matches before the project's first
  observation and after its last. (#3368)

## [3.8.7] - 2027-01-02

### Fixed

- Fixed the first-party Hermes plugin recording session lifecycle and user
  prompts for cron, subagent, and flush contexts. These contexts can use
  project-scoped recall without creating or writing a memory session. (#3524)

- Fixed the TypeScript SDK opening an MCP session for a tool call with an
  invalid `timeoutMs`. Wrapped methods and `callTool` now reject the call
  with `ConfigError` before sending a request. (#3541)

- Fixed pending TypeScript SDK calls failing when a superseded MCP
  handshake or tool listing returned an error after a refresh. The SDK
  now uses the current session for calls it has yet to send. (#3542)

- Fixed incomplete handoff listings in the TypeScript SDK when a root
  caller reused the owner option from another method. The SDK now
  raises `ArgumentError` and names the option the method accepts. (#3543)

- Fixed the Hermes plugin treating Windows home routes such as
  `C:/Work/Équipe` and `C:/Work/équipe` as duplicates and rejecting the
  entire route map. It now ignores only ASCII case, as the native hooks
  do for drive and UNC paths. (#3546)

- Fixed the TypeScript SDK silently dropping `includeExpired: true` and
  `includeSuperseded: true` in `api.search` and `api.searchExplain`. These
  methods now direct callers to `memory.query` before making a request. (#3554)

- Fixed the Hermes upgrade notice suggesting a workspace move that the
  server would refuse when another repository already used the old project
  name as a Git alias. (#3555)

- Fixed FTS5 searches such as `TITLE:alpha` and `Body : 東京` that returned
  matches outside the requested column. Both filters now accept any
  capitalization, including in CJK and Arabic searches. (#3540)

- Reduced the cost of long `memory_query` prompts when the raw observation
  fallback scans rows from interleaved projects. SQLite now filters those
  matches before ranking them, keeping repeated terms and their BM25 weights. (#3545)

- Fixed Gemini structured outputs losing the allowed values of enum fields
  such as a page's `tier` and `kind`. Schema preparation no longer drops
  `oneOf` and `const`: string choices become an `enum`, other unions become
  `anyOf`, and optional fields become `nullable`. (#3562)

- Fixed `ai-memory-importer document` shifting DOCX table values to the
  left when Word omits empty cells at the start of a row. The importer
  now preserves up to 32 leading columns specified by `w:gridBefore`. (#3538)

- Fixed `ai-memory-importer document` leaving Excel escapes in cached
  text results of XLSX formulas. Carriage returns now become spaces and
  literal strings such as `_x000D_` retain their spelling. (#3539)

- Fixed `ai-memory-importer agentmemory-vault` redirecting a full vault path
  to a file with the same name in a subfolder. Rerunning the import repairs
  affected links only when the old body and imported metadata still match.
  (#3547)

- Preserved the exit codes of `ai-memory-wikisync sync --check` when a
  pipe reader closes early. The command used to panic instead of reporting
  whether the checkout was in sync, had drifted or was blocked. (#3548)

- Fixed `ai-memory-wikisync` suggesting a different workspace or project
  when the server returned a bare 404. It now points to the server URL
  and the flags that enable the HTTP API. (#3549)

- Stopped `ai-memory-eval retrieval --qa` from reporting an A/B accuracy
  change when the two runs graded different questions. Each run still
  reports its own QA scores and retrieval metrics. (#3550)

- Fixed `ai-memory-wikisync sync --apply` reporting success when the server
  returned a different version immediately after accepting an import. It
  now reports the affected page and finishes the other pages before exiting
  with an error. (#3553)

- Kept the release heading link when viewing one version of the bundled
  changelog as HTML or Markdown. (#3411)

- Stopped the Windows wiki watcher from rereading every page in a project
  when saving one file also changed its parent directory's timestamp. (#3523)

- Preserved literal template markers in the macOS menu bar LaunchAgent's
  binary and home paths when rendering its plist. (#3529)

- Routed `export-okf` to the server profile selected by the checkout, matching
  the server used to read and write that project's pages. (#3530)

- Fixed the web inbox erasing a draft when an earlier send finished.
  Editing the subject or body while waiting now keeps both fields, the
  character count and keyboard focus. (#3536)

- Fixed the Pi extension recording T3 Code's next-prompt suggestions as real
  sessions. The extension keeps MCP tools registered but skips capture and
  handoff requests in copies marked with `T3_PI_CACHE_SESSION_ID`. (#3534)

- Fixed the Received and Sent views in `/web/inbox` omitting the sender's
  classification and supporting evidence when expanding a message. (#3556)

- Fixed Pi and OMP reporting a skipped resource on every start after
  `install-hooks --apply` rewrote their extension: the previous copy is now
  backed up under `<data dir>/backups/agent-extensions/` instead of beside the
  extension, and backups older releases left there are moved too. (#3558)

## [3.8.6] - 2027-01-01

### Fixed

- Fixed `ai-memory-wikisync sync` importing earlier pages before the
  server rejected an unknown `tier` in a later file. Sync now refuses
  the batch during planning and `--check` reports the refusal with exit
  code 4. (#3356)

- Fixed `ai-memory-wikisync sync` refusing body-only edits to exported pages
  whose server frontmatter carried a blank tag (such as `""`, spaces, a tab
  or a nonbreaking space). An import now accepts a blank tag only when the
  file's tag list matches the server's string tag list verbatim, order and
  whitespace included; new files, modified tag lists and non-string server
  tags stay refused. (#3355)

- Fixed the Hermes plugin's suggested history migration commands for
  project and workspace names starting with a dash. The CLI now receives
  each name as a value, so a move can finish with the intended merge. (#3370)

- Fixed the TypeScript SDK's `pages.update` dropping `consolidated_by: "agent"`
  on agent-curated session summaries, which let automatic `SessionEnd`
  consolidation overwrite the edit. It now raises `ProtocolError` before
  calling the change function and directs callers to `pages.patch`. (#3369)

- Fixed the TypeScript SDK returning current pages when a historical query
  was reused with `api.search` or `api.searchExplain`. Both methods now
  reject a nonblank `asOf` and direct callers to `query`. (#3405)

- Printed the source session id through `display_session_id` in the
  `ai-memory-importer` agentmemory replay failure message, as the plan
  output already does, so a long id is bounded to 64 characters plus `...`.
  The raw id could make the error line arbitrarily long. (#3417)

- Fixed the TypeScript SDK's `pages.write` silently ignoring a non-boolean
  `createOnly` value. Passing `"true"` could overwrite an existing page.
  The SDK now raises `ArgumentError` before sending a request. (#3448)

- Fixed SRT imports dropping literal times such as `<12:15>` and leaving
  strikethrough markup in the middle of words. WebVTT cues still omit
  inline timestamps. (#3488)

- Fixed `ai-memory-relay` stopping after a connection dropped while reading
  an HTTP 200 acknowledgment. It now retries the same batch with the same
  keys. HTTP 429 and oversized responses still stop the flush. (#3493)

- Fixed `memory_patch_page` accepting edits that hid a later heading inside
  a code fence or HTML comment when the edit repeated the heading or the
  heading had no title. (#3379)

- Applied the handoff body gate to the pending-handoff card on the
  `/api/v1` workspace and project overviews. Like the handoff listing, an
  unnamed non-root caller now gets the card's metadata with `redacted: true`
  and no `summary`, `open_questions` or `next_steps`; root and a named
  caller still get the body. (#3401)

- Added `X-Content-Type-Options: nosniff` to every `/web` and `/api/v1`
  response, matching the management console. The headers already sent the
  anti-framing pair (`X-Frame-Options: DENY`, `frame-ancestors 'none'`).
  (#3402)

- Fixed broken links and mismatched numbers in web footnotes when labels
  differ by Unicode case folding, such as `[^STRASSE]` and `[^straße]`. (#3406)

- Created the pre-migration backup archive owner-only (`0600`) on Unix. It
  holds every page, session and message in the data directory and used to
  take the process umask (`0644` on a default setup), readable by other
  local users. (#3408)

- Gave the auto-improve reviewer the same wikilink guidance as
  consolidation and bootstrap. Its prompt now asks the model to link a
  proposed page by path to related pages from the existing-page list in
  its input, so promoted gotchas, decisions, concepts and rules no longer
  stand alone in the graph. (#3456)

- Stopped `ai-memory-eval retrieval-compare` from printing zero scores
  and deltas when two reports have no questions in common. It now shows
  the question counts and explains why no scores are available. (#3459)

- Fixed the project dashboard showing the wrong response page after Back or
  Forward between tabs. Changing the sort order could also bring back a
  search you had left. (#3470)

- Fixed page titles and similar-page hints picking up shell comments from
  code fences inside lists or raw HTML blocks. A closing fence in a list
  could also hide the actual heading that followed it. The importer's
  `omc-wiki` and `agentmemory-vault` sources pick titles the same way.
  (#3471)

- Fixed `export-okf` failing for a whole project when a page deadline used
  an offset such as `-0300` or omitted the seconds. New writes and startup
  repair now preserve the deadline in an OKF timestamp. (#3499)

- Fixed `move-session --from-project` omitting the resolved workspace from
  the confirmation command. Running it from another checkout on the same
  server could move sessions from the wrong workspace. (#3396)

- Refused `ai-memory install-hooks --agent claude-code --scope project --apply`
  when the checkout's `.claude/settings.local.json`, or the `.claude` directory
  holding it, is a symlink (a Windows junction counts). The install used to
  follow the link and rewrite the file it named. `uninstall` skips the same
  link with a warning instead of rewriting it. The user-level
  `~/.claude/settings.json` dotfile symlink still works as before. (#3399)

- Fixed `backup` and `export-okf` replacing a usable archive with a gzipped
  error page or a truncated tar entry. Both commands now check the tar
  records before replacing the destination. (#3407)

- Created a missing data directory owner-only when `store_hook_auth_token`
  writes the hook credential pair (0700 on Unix, an owner-only ACL on
  Windows), as the other private directories already are. It used to take the
  process umask (0755 on a typical setup). The token files themselves were
  already 0600. (#3413)

- Percent-encoded the credential and pending-write IDs in the `/admin`
  request paths the `api-key rotate|revoke` and `pending-writes
  show|diff|approve|reject` CLI commands build. An ID containing `/`, `?`
  or `#` could change the request path or query. (#3414)

- Bounded `ai-memory run --env-file` like a `[run.profiles.*.env]` table:
  at most 128 entries, a key of at most 256 bytes, a value of at most 64 KiB
  and no NUL byte in either. The file used to be loaded without any limit
  and passed straight into the child environment. A file that exceeds a
  bound is refused before the harness starts. (#3419)

- Fixed `backup-agents` archiving the same file twice when both scopes
  found it. Running the backup from the home directory could produce
  an archive that `restore-agents` refused there. (#3452)

- Fixed `ai-memory show` listing recently active projects behind idle ones.
  The picker now counts session starts and observations when sorting
  projects and showing their age, even before the first wiki page. (#3453)

- Fixed `ai-memory lint` panicking after the server had finished a lint
  pass when a downstream reader closed the report pipe early. Other
  output errors now return a regular command failure. (#3490)

- Fixed `message pop`, `api-key add`/`rotate` and `user add-human`/`reset-password`
  losing track of what the server already did when writing to stdout failed
  for a reason other than a closed pipe, such as a full disk. `message pop`
  now copies the claimed message to stderr and names its ID and inbox; the
  key and password commands name the command that issues a new secret. The
  original I/O error is kept. (#3476, #3501)

- Warned at startup about a key a fallback entry does not recognise, in
  `[[llm_fallbacks]]` or a task's `fallbacks`. A misspelt `api_key_env` used to
  load silently and only failed once the primary was down. The warning names
  the full path, such as `llm_fallbacks[3].api_key_evn`; the key is still
  ignored, so existing configs keep starting. The warning about blank
  `[sanitize] allowlist` entries now appears too: it was emitted before
  logging started and never reached the log. (#3503)

- Applied `[auth] new_projects_restricted` on `ai-memory serve --transport
  stdio` too, not only on the HTTP transport. A project created by a stdio
  server (the start-up project or one made by an MCP write) used to land
  `open` whatever the setting said, so on a shared data dir it was readable
  by every DB user. The setting now takes effect before the start-up project
  is created, on both transports. (#3400)

- Fixed OpenCode subagent briefs showing up as your own preferences with
  `harvest_prompts = "interactive"`. The generated plugins mark child
  sessions as automation and keep capturing their prompts. The default
  `"all"` still harvests them. (#3416)

- Marked an OMP subagent's session as automation, so
  `[profile] harvest_prompts = "interactive"` no longer harvests the brief the
  parent agent wrote as your own preference. Setting
  `AI_MEMORY_SESSION_ORIGIN=automation` could not do this, because one OMP
  process hosts both your session and its subagents. Top-level sessions keep no
  origin. `ai-memory upgrade` regenerates the extension; sessions stored before
  that stay in the harvest. (#3482)

- Fixed `ai-memory hook` (and the SessionStart-spawned `backfill --server-url`
  worker) ignoring `AI_MEMORY_AUTH_TOKEN` from the process environment. Native
  hooks now resolve credentials in the documented order (`--auth-token`, then
  `AI_MEMORY_AUTH_TOKEN`, then `<data_dir>/auth-token`, then OIDC) instead of
  failing with `401` when `<data_dir>/auth-token` is unavailable (such as
  inside `ai-memory run --jail`). Marker-selected server profiles keep using
  only their own stored token. (#3521)

- Scrubbed the error message the health snapshot and `llm-test` report for
  every LLM error, not only for provider response bodies. An auth error can
  quote a credential from a token exchange; it now passes the built-in
  sanitizer before it is stored or shown. (#3415)

- Reduced memory use during embedding backfill. The list of current pages
  now holds only IDs and paths while waiting for the embedding provider. (#3434)

- Fixed `NEAR(...)` searches dropping the proximity constraint when an
  operand held punctuation, such as `NEAR(current.md beta)`,
  `NEAR(ui-refresh scroll)` or `NEAR(foo() bar)`. Such operands are now
  quoted as phrases instead of the group falling back to a plain OR of
  the words. (#3303)

- Fixed `workstream-search` dropping words such as `title:` inside quoted
  phrases. Searching for `"title: release notes"` used to match events
  containing only `release notes`. (#3446)

- Fixed direct observation inserts leaving the row and its primary FTS entry
  committed when the auxiliary CJK index write failed, which duplicated the
  observation on retry. The insert now commits as one transaction. (#3461)

- Fixed session observation search scanning every matching observation across
  all scopes before filtering by session, which made a small session page take
  tens of milliseconds on a large store. Small sessions (up to 128 rows) now
  probe FTS terms per session row through the session index, while larger
  sessions keep the FTS-first join so a rare term stays proportional to the
  matches. (#3462)

- Fixed search results for groups with spaces inside the parentheses.
  `alpha NOT ( beta OR gamma )` now excludes the same pages as
  `alpha NOT (beta OR gamma)`. (#3477)

- Named the right path when `memory_read_page` gets `sessions/<page id>.md`,
  built from the `id` of a query hit in place of its `path`. The not-found
  error now says which path to read. (#3516)

- Fixed `repair-backfill-timestamps` reopening a finished session. Once the
  repair moved the end before the imported observations, the project session
  list, recent session activity and the interrupted-session lookup read those
  observations as new work. Work already covered by the session's close count
  now leaves it closed, and a real later prompt still reopens it. (#3485)

- Fixed three credential formats that were stored in clear: the password of a
  `.netrc` entry, npm's `_auth=` and the `"auth"` value of a Docker
  `config.json`. The server and the client companions now redact them.
  An edited or line-numbered `.netrc` entry and `npm config set _auth VALUE`
  are covered too. `"auth": true`, `"auth": "userOnly"` and `_auth=${NPM_AUTH}`
  stay as written. (#3279, #3351)

- Fixed the `ai-memory-wikisync` post-merge hook skipping sync when a
  workspace, project, destination or included family started with a dash.
  Run `install-hook` again to update an affected hook. (#3395)

- Fixed slow `ai-memory-relay flush` failures on large batches. The relay
  now records a batch error in one SQLite commit instead of up to 256. (#3449)

- Fixed the XLSX importer showing `_x000D_` in place of a line break.
  Carriage returns now separate words, and escaped literal text such as
  `_x000D_` stays intact in shared and inline strings. (#3463)

- Fixed the Hermes upgrade notice skipping a temporary rename when the
  target's Git alias matched the old project name. The suggested
  `move-project` command used to fail with a name conflict. (#3473)

- Fixed `ai-memory-importer agentmemory-export --replay-observations`
  reporting a successful replay without mentioning events the server
  dropped. The manifest now records outcomes by session and the CLI
  warns about drops, as it does for external conversations. (#3495)

- Fixed `ai-memory-wikisync` reusing an old ETag when a new page arrived
  without one. After a server restore, `sync --check` could report that
  the repository was up to date while it still held the wrong page. (#3498)

- Stopped counting examples in HTML comments and raw HTML blocks as page
  links. OKF export and the web view now leave those examples as written.
  Startup removes the old link rows without editing the pages. (#3378)

- Fixed `ai-memory-eval retrieval --concurrency 0` reporting zero workers
  when it ran one. Server runs now reject limits above Tokio's maximum
  before loading the dataset instead of panicking after launch. (#3460)

- Fixed the shell eval example counting CRLF twice toward the 2,400-character
  rule limit. Changing line endings alone could make a proposal fail. (#3467)

- Fixed `export-okf` links that strict OKF readers could not resolve when
  a wikilink contained a space in the page name or fragment. The exported
  destination now uses `%20` and keeps literal percent signs in filenames
  distinct from URL escapes. (#3489)

- Fixed `backup`, `backup-agents` and `export-okf` exiting with a panic after
  writing an archive if the reader closed stdout. An empty `backup-agents`
  selection still signals the Docker wrapper to skip its file check. (#3478)

- Fixed page history reporting a stale version count when a write landed
  between the count and the listing. This could hide the link to older
  versions. (#3373)

- Sped up full-text page searches for long prompts on stores with many
  older versions. The search can skip ranking pages the filters exclude
  without dropping repeated terms from the prompt. (#3368)

- Changed the forget sweep and dream pass to read 1,024 pages at a time.
  Other reads can run between batches, and the planner no longer holds
  the entire project's frontmatter in memory. (#3412)

- Fixed CJK and Arabic searches returning pages and observations that
  matched only a configured stopword. The auxiliary index now applies
  the same stopword list as the primary search. (#3447)

- Refused Vertex AI credentials files whose `token_uri` points at a plain
  `http` host off loopback. The token exchange used to POST the refresh
  token, client secret or signed assertion to whatever endpoint the file named,
  in clear text. `https` endpoints and loopback `http` endpoints still work,
  and a file without `token_uri` still uses Google's default. (#3354)

- Fixed `ai-memory-importer document` dropping the date from XLSX cells
  formatted with a month and a time, such as `mmm hh:mm`. Two entries
  at the same time in different months now keep their distinct dates.
  The importer also recognizes `AM/PM` and `A/P` as time markers. (#3358)

- Fixed `ai-memory-importer document` shifting a DOCX table value left
  after a horizontally merged cell. The importer now keeps the column
  separators for the merged cell. (#3371)

- Fixed the Git commands suggested by `ai-memory-wikisync` for destinations
  containing pattern characters. Copying a command for `wiki[1]` could
  remove tracked files from `wiki1` too. (#3393)

- Stopped `ai-memory-relay` from reloading a deferred session's oldest pending
  event for every later batch in the same flush. This reduces the work needed
  to deliver other sessions after a partial acknowledgment. (#3432)

- Fixed the TypeScript SDK's `api.handoffs` repeating the first page or
  returning handoffs from other sessions when callers reused MCP options.
  It now rejects `after` and `acceptedBySession` before sending a request. (#3458)

- Fixed the TypeScript SDK dropping its cached capabilities when a refresh
  was already canceled or had an invalid timeout. Unrelated calls could fail
  if they had to repeat the handshake. (#3487)

- Fixed `bootstrap` dropping the newest commits first when the input
  budget could fit only part of the history. It now keeps the most
  recent commits that fit. (#3474)

- Fixed `lint` reporting a clean CRLF source as `code_stale` after
  `git rm --cached` and missing edits to files still on disk when
  Git's index marks them `assume-unchanged` or `skip-worktree`. (#3492)

- Fixed the web UI adding a wiki path to the recipient of an email link
  written as `<dev@example.org>`. (#3500)

- Preserved the server's page evidence count and the number of vectors on
  latest page versions in `ai-memory status --json`. The CLI previously
  reported only the vector total across all versions. (#3374)

- Fixed `backfill` panicking when a pipeline stopped reading its report.
  The exit status now reflects whether all selected sessions were imported. (#3454)

- Fixed missing Junie token totals and model names when `SessionEnd` omits
  the session ID. The hook now reads the journal for the session it closes.
  (#3475)

- Fixed the Jev choice adapter returning indexed scores when the LLM
  reranker requested an array. The server used to discard those scores
  and keep the original search order. (#3445)

- Fixed `AND`, `OR` and `NOT` next to a quoted phrase in search.
  `alpha NOT"beta"` used to search for the word `NOT` instead of excluding
  pages containing `beta`. (#3479)

- Clarified failed launch probes for projects selected by ID. The error now
  names the project ID, says whether it came from `--project-id` or the
  checkout's saved binding, and explains why that requires a reachable
  server. (#3349)

- Fixed the TypeScript SDK sending `null` filters from JavaScript as the
  word `null` in observation and token usage queries. Unset filters and
  paging options now use server defaults. (#3357)

- Fixed the TypeScript SDK silently dropping `appliesTo` and `enforcedBy`
  when a single-page input was reused in `pages.writeBatch`. The SDK now
  rejects the batch before it can erase profile metadata. (#3394)

- Fixed the document importer accepting a PPTX whose only text was
  automatically generated slide numbers. Decks with other text still
  keep visible slide numbers and the original slide order. (#3404)

- Fixed `ai-memory-wikisync` reporting a conflict on the first edit of an
  older export when the server page had a null or blank `title`. The title
  now keeps following the heading after the edit. (#3431)

- Stopped `ai-memory-wikisync sync --propagate-deletes` from deleting a page
  whose wiki frontmatter changed before reindexing. New sync and export
  baselines also track fields omitted from Git, such as `abstract`. (#3450)

- Fixed `ai-memory-importer agentmemory-vault` turning Obsidian table links
  such as `[[beta\|Beta]]` into plain text. A rerun repairs the links on
  unchanged pages imported by earlier versions. (#3451)

- Fixed `ai-memory-relay flush` removing queued events when the server
  returned an array in place of an acknowledgment or a result object.
  The whole batch now stays pending for retry. (#3496)

- Fixed the web page history showing an impossible version range when
  older versions expired. From a bookmark past the end, **Newer versions**
  and **Compare selected** now return to the last page of visible versions
  in one step and keep the selected comparison. (#3360)

- Fixed the web search form dropping an explicit result limit when
  changing filters or requesting a ranking explanation. The link to
  search all projects also keeps the limit and the explanation setting. (#3372)

- Fixed `ai-memory-eval retrieval` reporting scores for cutoffs the server
  could never reach. Server runs now reject `--ks` values above 100, and
  all engines reject zero. (#3376)

- Fixed the opt-in entropy filter of the experience pass skipping long session
  pages as repetitive. The ratio of repeated words rises with length, so a
  rule-based page with fifteen tool calls was already left out. A page now also
  needs fewer than 32 different words to count as repetitive. (#3441)

- Fixed `bootstrap --resume` repeating completed work when the file system
  listed unchanged docs or Rust modules in a different order. (#3468)

- Documented how to count session pages with missing vectors per question
  in a retained retrieval benchmark, even when the query's vector stream
  ran. (#1854)

- Fixed wikilink labels such as `<dev@example.org>` opening an email or
  web link instead of the wiki page in the web UI and OKF exports. (#3497)

- Fixed `repair-backfill-timestamps` skipping Qwen Code sessions or
  taking dates from a stale copy in the default store. Repair now reads
  from the same configured directory as `backfill`, including one moved by
  `QWEN_RUNTIME_DIR`, `QWEN_HOME` or `advanced.runtimeOutputDir`. `doctor`,
  `backfill` and the repair also resolve relocated stores from the captured
  environment, not the live one. (#3359, #3511)

- Fixed Codex token counts when a rollout has no numeric `input_tokens`
  in a usage record. Even a record with an output count could make the next
  response count earlier input again or hide the last session total. (#3377)

- Fixed Claude Code sessions being recorded with the model `<synthetic>` when
  the last answer in the transcript was a notice from Claude Code itself, such
  as an API error. The session now keeps the last model that used tokens.
  (#3443)

- Fixed macOS server updates failing with `Bootstrap failed: 5: Input/output
  error` and leaving the server stopped. `ai-memory setup`, when it updated a
  loaded LaunchAgent, and **Restart Server** in the menu bar app, after the
  data directory or the bundled binary changed, now wait for launchd to drop
  the old agent before they load the new one. (#3442)

- Fixed `ai-memory run codex` adding `resume <linked-id>` to explicit
  `exec fork` and `e fork` commands and to the `agents`, `queue`,
  `migrate-rollouts` and `migrate-nfs-db` utilities. Forks keep the chosen
  parent and now reject `--fresh`. Utilities run outside the linked session. (#3480)

- Fixed `backfill --force --session` failing to close a session after a
  new prompt was appended. Repeating the same import still adds no
  observations, even when two prompts share a timestamp. (#3494)

- Ran the local reranker's forward passes on a dedicated rayon pool of at
  most four threads. Each of a search's scoring workers used to fan candle's
  matrix multiplications out over the global pool sized to every core, so on
  a many-core host the workers of one search contended for all of them.
  `RAYON_NUM_THREADS` is no longer needed to cap the reranker. (#3386)

- Sped up raw observation searches when no wiki page matches. Both the
  primary and CJK indexes now skip matches before the project's first
  observation and after its last. (#3368)

### Security

- `ai-memory restore` no longer brings back a file named `HEAD` outside the
  wiki's own `.git`, so no restored wiki folder can act as a git repository
  with its own configuration. The left-out files are listed with the other
  git files a restore skips. (GHSA-9657-r2vm-25gv)

## [3.8.5] - 2026-12-27

### Fixed

- Fixed `ai-memory-importer agentmemory-vault` leaving credentials in
  subdirectory or file names unredacted in planned wiki paths and rewritten
  wikilinks when frontmatter provided a clean record ID. Each path segment
  now passes through `sanitize_external_text` before slugging, matching
  document and OMC imports. (#3325)

- Fixed `ai-memory-relay` panicking when a pipeline closed stdout early.
  The relay now keeps the command's exit code and reports delivery errors
  on stderr. (#3329)

- Fixed `ai-memory-wikisync sync` overwriting a wiki edit after an
  accepted import failed to read back. A retry now checks the page
  content as well as the version ID before an update or deletion. (#3322)

- Stopped the TypeScript SDK's `pages.update` from erasing a whole YAML
  frontmatter block when a page started with a scalar or list. The SDK
  now refuses the update before calling the change function. (#3331)

- Fixed the TypeScript SDK's `pages.update` silently dropping an extra
  relation name or source-file key from hand-edited frontmatter. It now
  raises `ProtocolError` unless the change replaces or clears that field.
  (#3328)

- Fixed `retrieval-compare` silently counting a question twice or dropping
  a result when a report contained duplicate question IDs. The command now
  identifies the report and repeated ID before comparing runs. (#3327)
- Sped up web pages with many footnotes by looking up each label in a set
  instead of scanning all definitions for every reference. (#3323)
- Fixed `backup-agents` skipping the global and project skills that
  `install-skills` writes for Hermes and WorkBuddy. `restore-agents` now
  restores those skills using the receiving machine's agent homes. (#3334)

- Fixed `ai-memory run` naming the wrong URL when its startup health check
  fails. The `--require-server` error said it could not reach
  `/workstream/runs` and the offline warning named the bare server URL; both
  now name the `/healthz` URL that was probed, base path included.
  `ai-memory healthcheck` also names that URL when the probe times out or
  gets a non-2xx answer. (#3335)

- Fixed the client log leaving out the startup health check. `ai-memory run`
  now logs the probed URL, the result and the elapsed time: a failed probe at
  `warn`, an answered one at `debug`. `ai-memory recover`, which reports an
  unreachable server itself, logs a failed probe at `debug`. (#3336)

- Fixed a `[sanitize].extra_patterns` entry that starts with a repeated
  character class taking time that grew with the square of a long line full
  of stripped control characters. A pattern with no assertion, or with its
  assertions only at the start, now takes one linear pass and redacts exactly
  what it did before. A test now pins the boundary handling of every built-in
  rule. (#3320)
- Fixed the relay and importer spools keeping a credential that sat right
  after a removed control character or terminal escape sequence, such as
  `word\x07AKIA…`. The client scrub now treats a removed character as a word
  boundary and removes escape sequences whole, as the server does, and shared
  test vectors hold both to it. A credential glued directly after an escape
  sequence (`\x1bPASSWORD=…`, `\x1b[AKIA…`) stays redacted too. (#3321)
- Fixed the server sanitizer keeping a credential glued directly after a
  terminal escape sequence: the escape took the credential's first character
  with it, so no rule matched what was left. The sanitizer now also matches the
  text with the escape kept, and a test holds both sanitizers to everything
  the 3.8.4 release redacted. (#3346)
- Fixed a page path holding an AWS, Google OAuth client, Atlassian, age or
  SendGrid key that a slugifier had lowercased (`akia…`) being accepted as a
  new page name. Page paths are now also checked against those rules without
  regard to case; text scrubbing is unchanged. A page that already exists at
  such a path can still be read, edited and deleted; only creating one is
  refused, and consolidation writes its updates for such a page under a
  redacted name. (#3344)

- Fixed the Hermes plugin reading from the wrong project when the Git remote
  contains a vowel sign or another combining mark the server keeps, such as
  `org/भारत`. The plugin now names projects with the same Unicode rules as
  the server. (#3340)

- Fixed `ai-memory-importer` using headings inside HTML comments as
  page titles when importing OMC wikis and agentmemory vaults. Existing
  pages keep their stored titles. (#3341)

- Fixed missing backlinks for Markdown reference links and inline links
  split across lines. The web view already opened these links. The server
  refreshes the index for existing pages once on startup. (#3343)

- Fixed Codex session totals stopping at the live batch limit or coming
  from a different copy of the rollout. The native hook now reads the
  cumulative totals from the file named by the session-end event. (#3345)

## [3.8.4] - 2026-12-27

### Fixed

- Fixed `memory_handoff_cancel` reporting an open handoff when another
  caller had already accepted or expired it during the request. (#3313)

- Fixed `memory_patch_page` reporting success when an unclosed code fence
  or HTML comment hid an `add_section` heading, or when an append or
  replacement hid the headings after it. The patch now fails without
  changing the page. (#3314)

- Fixed footnote links in the web UI jumping to a heading with the same ID.
  The heading keeps its anchor and each reference reaches its footnote,
  including a reference spelled in another case (`[^Note]` for `[^note]`). (#3312)

- Fixed **Download .md** in the web page view converting CRLF line endings
  to LF. The downloaded body now keeps the line endings stored in the wiki. (#3315)

- Fixed `ai-memory-importer document` shifting the first row to the left
  when a DOCX document or PPTX slide started with a table whose first
  cells were empty. (#3311)

- Stopped `ai-memory-wikisync sync` from overwriting or deleting a wiki
  edit when the index still reports the old page ID. A concurrent edit
  or deletion in Git now triggers a conflict. (#3317)

- Fixed auto-improve eval gate output scrubbing to use the configured
  `[sanitize]` rules (`extra_patterns` and `allowlist`) instead of only the
  built-in patterns across manual, MCP, admin, and scheduled per-session and
  experience runs, covering both `eval_results[].reason` and eval rejection
  evidence. (#3305)

- Tightened five sanitizer and page-path edge cases from the #3299 review.
  Text scrubbing now treats removed control characters and terminal escapes as
  matching boundaries for anchored rules (`sk-`, `AKIA`, `*_PASS`/`*_PWD`,
  and similar rules) without reopening split-secret bypasses. The page-path
  token-boundary exemption now applies only to `ai_memory_key`, so other keys
  glued after a letter or digit are refused as text scrub redacts them.
  Lowercase word-slug exemptions in page paths no longer swallow and hide a
  following credential. The path check now inspects JSON-escaped views so
  escaped keys in raw bootstrap paths are renamed before progress rows are
  stored. Consolidation's pre-#1943 legacy rule lookup now derives its path
  from the scrubbed title. (#3304)

- Fixed three gaps where credentials could be stored. `POST /messages/send`
  scrubbed with the built-in rules only, ignoring `[sanitize].extra_patterns`
  and `allowlist`; it now uses the configured sanitizer. The store writer now
  accepts handoffs and messages only after they have been scrubbed, so a caller
  that forgets does not compile. Writing a new page whose path contains a
  credential is now refused with a client error that does not repeat the path.
  Ordinary names that only resemble a credential, such as
  `claim_handoff_….md`, `sk-learn-….md` or `ops/.aws-setup.md`, are still
  accepted, and consolidation and bootstrap rename a path segment that carries
  one instead of failing the whole batch. A page already stored at such a path
  can still be updated, deleted, restored and moved into another project.
  (#3279, #3299)

- Stopped `ai-memory-wikisync sync` from importing over a page when the
  server's wiki file and index disagree about its pin. Deleting a page
  pinned in either place now requires `--prefer repo`. (#3281)

- Fixed page writes and message sends silently extending a time without a
  UTC offset to the end of the day. New deadlines that include a time now
  require an offset. Bare dates still expire at the end of the UTC day. Only
  the `expires_at` argument of page writes and message sends is checked: an
  `expires_at` in page frontmatter, including pages written before the
  upgrade, keeps its end-of-day reading. (#3282)

- Fixed missing backlinks and graph edges for Markdown links with escaped
  punctuation, such as `[plan](notes/plan\(draft\).md)`. The next `serve`
  start repairs existing pages' link rows once in the background. (#3284)

- Fixed `memory_read_session_observations` returning the wrong session when
  no other session had recent activity. If sessions overlapped, the default
  read now picks the one that ended last, even if it started first. (#3319)

- Fixed project and session usage filters selecting the wrong calls or
  rejecting valid ranges when timestamps included fractions of a microsecond.
  Dashboard links now keep that precision when you change the sort order. (#3294)

- Fixed wiki searches such as `title : NEAR(alpha beta, 0)` losing the column
  and distance constraints when spaces surrounded the colon. (#3295)

- Fixed searches that missed a matching session when many observations from
  one session filled the first results window. Search now checks up to 96
  more matching observations for distinct sessions when it has too few. (#3274)

- Fixed long search prompts returning excerpts about 1.7 times longer than
  short ones. An excerpt for a query over 12 words now keeps the token budget
  of a short query's excerpt, 24 tokens for a page and 16 for an observation,
  so the context an agent receives no longer grows with question length. In
  the 3.8.2 release benchmark, context for long questions grew about 10% with
  no change in accuracy. (#3258)

- Preserved `--project-strategy repo-root` when reinstalling or refreshing
  DeepSeek Harness (DSH) hooks. With `AI_MEMORY_HOOKS_HOST_ROOT` set, an
  upgrade also keeps the server URL from the generated `dsh/hooks.json`. (#3283)

- Preserved `--project-strategy repo-root` when reapplying Cline hooks.
  Each generated event script keeps its own setting until an explicit
  `--project-strategy` changes it. (#3285)

- Fixed `ai-memory-importer document` advancing a date-only XLSX cell by a
  day when its hidden time rounded up to midnight. (#3316)

- Fixed `backup-agents --agents junie --scope project` skipping the project's
  root `AGENTS.md`. It now backs up both that file and `.junie/AGENTS.md`. (#3293)

- Fixed `install-hooks --agent cline --scope project` exiting with an error
  before previewing or writing anything. It now writes the nine Cline hook
  files to `.cline/hooks` in the current checkout, as `--help` and the install
  guide describe, and leaves `~/.cline/hooks` untouched. Like the Claude Code
  project file, it warns while git does not ignore `.cline/hooks`. (#3280)

- Fixed `message pop` claiming shared mail when given an empty or
  whitespace-only `--agent`. The CLI now rejects the flag before sending a request. (#3296)

- Fixed `message pop` losing a claimed message when stdout was closed. The
  command exited with a panic after the server had claimed the message. It now
  writes the message to stderr and exits 1 with the message id. `message send`,
  `cancel`, `purge` and an empty `pop` finish normally when the reader closes
  stdout, like the other reports. `api-key add`, `api-key rotate`, `user
  add-human` and `user reset-password` exit 1 with the command that issues a new
  secret instead of panicking, and never print the secret to stderr. (#3292)

- Fixed the sanitizer storing several common credentials in clear. It now
  redacts Hugging Face, SendGrid, Vault, DigitalOcean, Databricks, Shopify and
  Atlassian tokens, Stripe test keys, Google `ya29.` access tokens and
  `GOCSPX-` client secrets, `whsec_` signing secrets, age identities, Slack and
  Discord webhook URLs, the signature of a presigned URL, URLs with a password
  but no user (`redis://:pass@host`), `curl -u user:pass` (a later command's
  `sudo -u` is kept), `--password VALUE`
  and a bare `SECRET=`. The scrub in the relay and importer covers the same
  formats. Text stored before the upgrade is not changed. (#3288, part of #3279)

- Fixed passwords that the sanitizer stored in clear: a JSON or dict password
  under 8 characters or with spaces, `*_PASS` and `*_PWD` assignments, an unquoted
  `passphrase` or `pwd` value with a digit or symbol, and the `Pwd=` of a
  connection string. Booleans, placeholders, code types, `pwd` paths and
  function calls such as `SHADOW_PASS = createPass(gl)` are kept. A quoted `password` value that is ordinary text, such as a validation
  message, is now redacted too. Text that is already stored is not changed
  (#3290, part of #3279).

- Clarified how Claude Projects loads plugins in cloud threads, that the
  release plugin needs the ai-memory executable there, and how to check that
  its hooks run. (#3273)

- Stopped the Hermes plugin from suggesting a merge while the server was
  renaming the same project after its Git remote. The project kept its
  history and needed no merge. (#3318)

## [3.8.3] - 2026-12-26

### Fixed

- Fixed token usage missing from the per-response breakdown when a capture
  exclusion reduced a tool call to its metadata. The server dropped the token
  counts that came with the event, and the client had already moved past them,
  so only the session total was right. It now keeps the counts; the command,
  arguments and output are still left out. (#3261)

- Fixed `ai-memory-importer document` importing XLSX dates and times as bare
  numbers such as `46381`. They now import as ISO dates such as `2026-12-25`,
  so they can be read and searched. (#3262)

- Fixed `PATCH /admin/users/{username}` and `ai-memory user patch` silently
  ignoring `--name ""` and `--email ""` clears. Explicit JSON `null` values now
  clear the stored column while omitted fields stay untouched, and non-null
  `name` and `email` updates now apply the same trimming, lowercasing,
  blank-to-null normalization, and email validation as user creation. (#3267)

- Fixed `ai-memory-importer document` copying credentials from local file
  names into the planned wiki `destination_path`. The file stem is now
  sanitized before the 64-character slug cut, matching `title` and
  `source_filename`, while ordinary file names keep the same path. `ai-memory-importer
  omc` now redacts its page paths the same way. (#3269)

- Fixed `POST /admin/api-credentials` accepting empty, whitespace-only,
  untrimmed, and unbounded key labels (including `ai-memory api-key add
  --label "   "` and the management console's admin key form). The endpoint
  now trims `label` and enforces the same 1-to-128 character rule as
  `POST /management/v1/credentials`, answering `400 Bad Request` when invalid.
  (#3271)

- Fixed `repair-backfill-timestamps` skipping a session when its transcript
  exceeded one page of 4,096 events. The command now checks up to 16 pages
  and submits a time range only when it reaches the end. (#3275)

- Fixed `ai-memory-importer document` losing a column separator in DOCX
  and PPTX tables when a blank cell was self-closing or contained an
  empty paragraph. Values after the blank cell now keep their position. (#3276)

### Security

- `ai-memory run`, `ai-memory workstream rename` and the lifecycle hook no
  longer run a program that a checkout's own git configuration names when they
  record the checkout's state: they read it with libgit2 instead of `git
  status`. The Windows git fallback of `ai-memory bootstrap` no longer runs
  one on `git log` either (GHSA-22ff-5c5j-57wj).

- On a server with restricted projects, write requests now re-check the
  caller's project access inside the write, not only before it, so access
  removed while a request is in flight applies to that request too. This
  covers page, handoff and message writes (MCP, `/messages/*` and the browser
  mailbox), consolidation, lint, auto-improvement and feedback. Open projects
  and single-user installs behave as before. (GHSA-4574-3j4v-5v5f)

- Auto-improvement proposals and review runs, and the saved progress of
  `ai-memory bootstrap`, now pass the configured privacy filter before they
  are stored, like page and handoff writes. A credential in a proposal's
  title, rationale, body, evidence or patch, in a run's summary, warnings or
  rejected suggestions, or in a bootstrap chunk's pages or rationale, is
  redacted in the pending review, its diff, the approved page and later
  review prompts. Structured fields are checked key by key, so a
  `"password": "…"` entry is caught too, in page frontmatter as well.
  Proposals, runs and bootstrap progress stored before the upgrade keep the
  text they were stored with (GHSA-6fpm-xh8x-r46x).

## [3.8.2] - 2026-12-25

### Fixed

- Fixed labelled wikilinks inside Markdown tables. A table cell needs the label
  separator escaped (`[[decisions/wal\|WAL mode]]`, the form Obsidian writes),
  and that form was read as a page name ending in a backslash. The web UI showed
  it as literal text, the link was missing from the link graph and backlinks,
  and `export-okf` left it unconverted. Stored pages get their link rows
  corrected by a one-time background repair at the next `serve` start. (#3204)

- Stopped `workstream-search --before-sequence` from repeating the newest
  page when an older server ignored the cursor. The CLI now exits with an
  error before printing events outside the requested range. (#2491, #3207)

- Fixed `ai-memory-relay status` counting the same event as both pending and
  acknowledged when a flush completed between counter reads. Each report now
  reads all counters from one snapshot of the queue. (#3208)

- Stopped `ai-memory-wikisync sync` from dropping metadata such as
  `pinned: yes` or `tier: 1` on a body-only edit. Sync now refuses imports
  when the server file's declared tier differs from the index, its pin is
  neither boolean nor null, or its entire frontmatter is a list or non-null
  scalar. These pages still export. (#3213)

- Fixed `ai-memory-eval retrieval --no-embedding-cache` reusing document
  vectors when a server override supplied a cache directory. Reports now
  reflect the effective cache setting on each side of a comparison. (#1973, #3215)

- Kept WebVTT caption words intact in document imports. The importer used
  to insert ruby pronunciation guides between characters, so a search
  for `東京` could miss a caption imported as `東とう京きょう`. (#3216)

- Fixed OpenAI-compatible Chat Completions discarding valid answers when
  the provider reported only part of the token usage. A missing count no
  longer triggers a second generation in strict mode or masks a token
  budget stop. (#3217)

- Fixed **Copy markdown** and **Download .md** returning `undefined` when
  a heading or footnote used the `page-markdown` anchor. Both actions now
  preserve a leading blank line. (#3218)

- Fixed `profile review` reporting a preference as forgotten after you removed
  a numbered copy left by an older harvest. The harvester now keeps the
  surviving entry up to date. Removing the last copy still sticks. (#3220)

- Fixed spaced `title:` and `body:` search filters losing their column and
  searching every column instead. Whitespace around the colon now works with
  terms, quoted phrases and explicit operators. (#3221, #3222)

- Fixed `/web/inbox?workspace=<ws>&project=<alias>` leaving a project alias
  unresolved after scope lookup. The inbox now matches the resolved project's
  stored name for the scope selector, composer availability and `?agent=`
  pre-selection, and uses the unambiguous project name in tab, editing,
  pagination, state-filter, and project links. (#3224)

- Fixed the Hermes plugin losing the working directory after a session
  switch with `AI_MEMORY_PROJECT` set. The first prompt in the new session
  now records the directory under the configured project. (#3227)

- Stopped the TypeScript SDK's `pages.update` from silently dropping metadata
  with incompatible types. A body edit on a page with `tags: [rust, 2026]`
  used to erase both tags. The SDK now reports the field before writing so
  the caller can replace or clear it explicitly. (#3228)

- Reduced CPU time for long search prompts on pages and observations with
  many matches. Search now shows an excerpt around the first body match
  for long queries and keeps all terms for FTS5 ranking. (#3225, #3229)

- Fixed `memory_query` returning the pages a query excludes when `NOT` touches
  a parenthesis, as in `alpha NOT(beta)`. `AND(` had the same problem and
  matched pages holding only one of the terms. (#3230)

- Fixed the agentmemory and claude-mem importers leaving the start of a private
  key or a shortened token in a page title, and the document importer doing
  the same for a spreadsheet cell longer than 4,096 characters or a sheet
  name longer than 120. Titles, long cells and sheet names are now redacted
  before they are shortened. (#3231)

- Fixed `install-instructions`, `profile apply` and `uninstall` acting on a
  managed block shown in a fenced code example instead of the real one. (#3232)

- Fixed the Windows git fallback committing half-written pages, and failing to
  read the history of a wiki that has no commits yet. (#3233)

- Fixed the profile digest leaving entries out, or not appearing at all, when
  every entry fit the budget but the "more entries" line did not. (#3234)

- Fixed a profile entry's `applies_to` tag or path being able to close the
  untrusted-content fence around the digest. Only the statement was escaped.
  (#3235)

- Fixed `ai-memory-wikisync` creating directories on the other side of a symlink
  or junction before refusing a `--dest` that goes through it, including a
  `--dest` that climbs out of a link with `..`. (#3236)

- Fixed a session started at a Windows drive root being filed under a project
  named `C:`. A drive root now has no project name, like `/`. (#3237)

- Fixed agent configs saved with a UTF-8 BOM (Notepad, Windows PowerShell 5.1)
  being treated as unreadable. `uninstall` stopped with an error, and
  re-applying `install-hooks` turned prompt capture back on after
  `--no-capture-prompts` and dropped the project strategy. `doctor` also
  missed a leftover agentmemory MCP entry in such a file. (#3238)

- Fixed Antigravity reply capture getting stuck after a tool output line
  exceeded the 8 MiB transcript scan limit. With assistant capture enabled,
  later hooks can reach the reply without repeating the prompt. (#3240)

- Fixed the web UI and `export-okf` turning a page link such as
  `![[notes/setup|Setup]]` into an image. The link now stays clickable
  and survives reindexing the exported page. (#3242)

- Stopped `memory_patch_page` from writing duplicate headings through edit
  content. An append that repeated a section heading could leave the next
  edit unable to address that section by name. (#3243)

- Fixed the container wrappers skipping host command routing and archive
  mounts when `--language` preceded the command. Backups to external paths
  could appear to succeed and disappear with the helper container. Both
  wrappers now pass `AI_MEMORY_LANGUAGE` to the helper. (#3244)

- Prevented duplicate session page titles when several sessions started close
  together with the same prompt and shared the first eight characters of their
  IDs. If the short suffix is already in use, the title and matching heading
  now use the full session ID. (#3245)

- Kept fractional-second time filters when sorting or filtering token usage
  in the project and session dashboards. (#3246)

- Fixed the web inbox cutting off valid text after emoji when composing or
  editing a message. Overlong pastes stay in the field for correction. (#3247)

- Fixed `purge-project --confirm` leaving this client's checkout bound to
  the deleted project ID, which prevented the next `ai-memory run` from
  starting in that checkout. (#3214)

- Fixed `move-project` losing a renamed checkout's project selection on a
  true move. After switching the checkout to the destination workspace,
  `run` could start a second project under the old name. (#3219)

- Fixed `ai-memory backfill` importing nothing from a native transcript with
  more than 4,096 events. Backfill now reads the transcript in pages and
  imports it as one session. A session that reaches the per-session page,
  event or byte cap, or the rest of the run's 50,000-event total, imports what
  fit and says where it stopped. (#3212, #3223)

- Stopped `backup-agents` from replacing a working archive when a file or
  directory name contains a literal backslash or cannot be encoded as UTF-8.
  Previously, `restore-agents` could reject the new archive or restore a file
  under a different name. (#3226)

- Stopped an outdated checkout link from hiding the current project in
  `ai-memory show` and `show --json` after a marker change. With `--no-scan`,
  the picker now skips the stale link. (#3241)
- Fixed `ai-memory show` refusing to launch a checkout after `rename-project`
  when its marker still named the old project. The picker now launches it by
  the project ID saved in the checkout's binding, and refuses it with an
  explanation while the server is unreachable. `show`, `continue` and `resume`
  also stopped saving that binding under a name derived from the directory
  they were started in, which broke the next launch. (#3239)

- Fixed session summaries, consolidation, late assistant replies and session
  purges reading every observation of the project to answer for one session.
  Eleven statements filtered by session and by project, and SQLite picked the
  project index: on a store without planner statistics, and on a large one
  because the sampled statistics can estimate the project to be smaller than a
  session. On a 1.7-million-observation store, delivering queued hooks read
  about 50 MB per event and the hook spool grew faster than it drained. The
  statements now name the session index. (#3248)

- Fixed retained facts losing their edges when a cold episodic page is
  compacted. `Vec<String>` was kept as `Vec<String`, `load_pages()` as
  `load_pages`, `.env` as `env`, and `.github/workflows/ci.yml` or
  `/etc/caddy/site.conf` without the leading dot or slash. Code spans are now
  kept as written and paths keep their start. The verbatim diagnostics an LLM
  consolidation prompt keeps from long observations are mined the same way.
  (#3250)

- Fixed `ai-memory-importer document` importing XLSX checkbox and formula
  booleans as `1` and `0`, which read as numbers. They now import as `TRUE`
  and `FALSE`, as the sheet shows them. (#3251)

- Fixed `ai-memory-importer document` leaving SRT position and style blocks
  such as `{\an8}` in the imported transcript. Other text in braces is kept.
  (#3252)

- Fixed web page links whose `#anchor` or `?query` contains a colon.
  `[[notes/foo#Step 1: build]]` and `[x](foo.md#step:1)` rendered as a dead
  `#` link, although the link index already counted them. A colon before the
  anchor or query still marks a scheme and stays refused. (#3253)

- Fixed page titles taken from an HTML comment. A page without a `title:` whose
  body opened with a commented template (`<!--`, `# Template`, `-->`) was
  indexed as "Template" instead of its own heading, and the duplicate-page
  check compared new pages by that text. An existing page keeps its stored title
  until it is next written. (#3255)

- Fixed native hooks losing transcript data when the hook spool was full. The
  spool refused the event at its 10,000-file cap but reported it as queued, so
  the hook marked the transcript as read and its token usage (Claude Code,
  Codex) or prompts and captured reply (Antigravity) never reached the server,
  even after the spool drained. A refused event now leaves the transcript
  unread and gets one direct delivery attempt of up to 200 ms, as an oversized
  event already did. Usage and prompts then go out with a later event that
  fits; an Antigravity reply only with a later `Stop` of the same turn. A `Stop`
  whose prompts were refused too skips the direct attempt, so its reply is not
  sent twice or ahead of its prompt. (#3256, #3259)

## [3.8.1] - 2026-12-23

### Security

- Prepared the Windows release for an Authenticode-signed `ai-memory.exe`, with
  a SignPath Foundation certificate and each release approved by hand. The exe
  now carries an embedded product name and version. This release's exe is
  still unsigned because the Foundation has not issued the certificate yet;
  check it against its `.sha256` file. Once signing starts, the release refuses
  to publish an unsigned or mis-signed exe and the release notes carry the
  SignPath attribution. (#2772)

### Fixed

- Stopped `ai-memory-wikisync` from turning a derived page title into an
  explicit one. Export wrote the title the server derives from the body's
  first `# ` heading (or the path) as `title:` in the file's frontmatter,
  and the next import sent it back, so the page kept that title after its
  heading changed. Export now writes `title:` only when the page sets one in
  its frontmatter. A file exported by an earlier version still has the line:
  its first import no longer sends it back while it matches the derived
  title, and the next sync rewrites the file without it. In a clone without
  sync state, `sync` and `export` rewrite such a file instead of refusing it
  as a conflict, and `sync --check` reports it as drift until the rewrite is
  committed. A `title:` line added in Git is still sent, even when it matches
  the heading. A page already imported this way keeps its explicit title;
  delete the `title:` line in Git to let it follow the heading again. (#3173)

- Fixed `/admin/activity/by-client` booking every tool call on a stateless
  HTTP server to `rmcp`, the server's MCP SDK, instead of the client. A
  2026-07-28 call is now labelled by the client info it carries, and a
  stateless legacy call falls back to the proxy's agent label, then
  `unknown`. (#3153)

- Fixed the PowerShell wrapper not recognizing paths under home when `$HOME`
  uses an 8.3 short name such as `C:\Users\RUNNER~1`. Archives and working
  directories under home got a separate mount instead of `/host-home`.
  (#3154)

- Fixed the desktop installer leaving an install without its hooks when copying
  them failed or was interrupted. The binary was already in place by then, so
  the next run took the install as finished; the hooks are now copied first.
  (#3165)

- Fixed the container wrapper and standalone hook installer rejecting valid
  checksums on systems with older mawk, including Debian 12. The wrapper
  also detects outdated per-platform images on those systems again. (#3141)

- Kept `ai-memory bootstrap` working when the README is not UTF-8, such as the
  UTF-16 file Windows PowerShell's `>` writes. The README is now skipped, as
  docs and rules files already were, instead of failing the run. (#3155)

- Fixed the interactive pickers leaving old rows on screen when a title or
  folder name holds wide characters such as Chinese, Japanese or emoji. Rows
  are now cut to terminal columns instead of a character count, so none of
  them wraps. (#3166)

- Kept the latest nonblank assistant Stop excerpt in consolidation and
  auto-improve prompts when sampling long sessions. The projection now
  reserves room for its footer so it cannot cut off an answer that fits. (#3150)

- Fixed `ai-memory bootstrap` failing in a repository with no commits yet. It
  now reads the README, docs and rules files and finds no history. (#3156)

- Fixed a line that opens with an issue reference or hashtag (`#123 fixes
  ...`) being taken for a Markdown heading. Search hits found by meaning,
  entity or link no longer drop it from their snippet, consolidation keeps a
  page summary that starts with one, and compaction and the duplicate-page
  check read it as the page's first prose. (#3167)

- Fixed retrieval comparisons omitting the document embedding cache setting.
  A/B reports and `retrieval-compare` now mark each side that recorded
  the cache as enabled. (#3149)

- Fixed config and credential files saved with a UTF-8 BOM, as Notepad and
  Windows PowerShell 5.1 save them. `install-hooks --apply` and
  `install-mcp --apply` no longer refuse such an agent config as "existing
  file isn't valid JSON"; the BOM is dropped when the file is rewritten and the
  backup keeps the original bytes. `llm_api_key_file`,
  `[auth].bearer_token_file` and saved server-profile tokens no longer send
  the BOM as part of the key or bearer, and stored OAuth logins in `auth.json`,
  Codex's `auth.json` and Google credential files now load. (#3157)

- Fixed a session page keeping its old heading after a title collision when the
  body used Windows (CRLF) line endings. (#3169)

- Fixed retrieval evaluations preparing the local reranker after a later
  `AI_MEMORY_RERANKER` override disabled or replaced it. The baseline and
  candidate now report the reranker selected by their final override. (#3136)

- Fixed one consolidation batch splitting a rule in two when it stated the same
  title twice and another title shared its slug: the repeated title now updates
  the renamed page instead of creating a numbered copy. (#3158)

- Fixed `ai-memory run` dropping `--no-daemon` when adopting an existing
  Codex session. Hooks could report to the run that started the shared
  daemon instead of the current run. (#987, #3148)

- Fixed auto-improve losing sight of `_global` rules once that project had 100
  newer session pages: session pages no longer count toward the limit, so the
  duplicate check still sees the standing rules. (#3159)

- Warned when a preserved MCP bridge points to a missing executable, naming
  the client config file to edit even if the server URL is current. A kept
  session-aware Claude Code bridge now gets this warning and the server URL
  warning too. (#3125, #3142)

- Fixed Gemini structured requests failing with "recursive $ref depth exceeded"
  for schemas that are only deeply nested: the limit now counts followed
  `$ref`s. (#3160)

- Fixed reconcile keeping a page's "missing once" mark when a store read failed
  on a pass that found the file, which let a single later absence remove the
  page from the index. (#3171)

- Preserved comments on the parent table and other servers when applying
  `install-mcp` to Codex or Grok. If `mcp_servers` is not a TOML table,
  the installer now leaves the file untouched and reports the problem. (#3146)

- Fixed the OpenCode Responses path accepting a failed or content-filtered run
  as an answer: it now reports the status and the provider's reason. (#3161)

- Fixed missing Hermes recall and session briefings when a Git remote identity
  exceeded 512 bytes or contained whitespace or control characters. The plugin
  now reads the project the server used for capture. (#3147)

- Fixed the OMC wiki import refusing a directory where two file names differ
  only in non-ASCII letters, such as `会議.md` and `設計.md`. Each now gets a
  digest suffix. A name that does not collide keeps its path. (#3162)

- CLI commands run in a checkout whose git remote the server does not accept
  as an identity (whitespace or an empty segment in the path, or more than
  512 bytes) now use the folder name, the project hook capture writes to,
  instead of a name built from the remote. `ai-memory doctor` no longer sends
  such a remote to the server, which refused it. When earlier versions wrote
  pages, messages or runs under the remote-derived name, `doctor` names it
  and prints the `ai-memory merge-project` command that joins it to the
  folder project. (#3147)

- Fixed the Hermes plugin raising an error into the turn when the user's prompt
  was too long for a URL. Recall now sends long prompts in a `POST` body.
  (#3163)

- Re-applying `install-mcp` (and the `ai-memory run` auto-wire that repeats
  it after an upgrade) no longer drops keys you added to ai-memory's own
  server entry, or turns a disabled entry back on. On Codex and Grok the
  rebuilt `[mcp_servers.<name>]` keeps the header comment, settings such as
  `startup_timeout_sec`, `tool_timeout_sec`, `enabled_tools` and the `oauth`
  table, and any custom header next to `Authorization`. The JSON and Zed
  clients keep the user's keys the same way. A user's `enabled = false`, or
  `"disabled": true` in Cline, now stays, and the installer warns that the
  client will not load ai-memory until it is turned back on. (#3152)

- Fixed `ai-memory-importer claude-mem` not finding the default database on
  Windows, where `HOME` is usually unset. On Windows it now reads
  `USERPROFILE` first, the home directory claude-mem itself uses. (#3164)

- Fixed session consolidation missing a captured assistant reply that arrived
  after the worker read the session. The existing job now runs once more for
  replies it missed, without creating another handoff. (#3172)

- Fixed `ai-memory-wikisync sync --apply` sending an outdated draft to the
  server when a repository file changed or disappeared during planning.
  Sync now skips that import and still applies the other pages. (#3184)

- Fixed a race in the TypeScript SDK that could send a conditional write to
  a server without `expected_page_id` support when a concurrent capability
  refresh replaced the session. Pending calls now use the new tool list. (#3185)

- Fixed HTTP 414 errors in the TypeScript SDK's `api.search` and
  `api.searchExplain` by sending long searches in a JSON request body. (#3186)

- Fixed `install-mcp --apply` resetting a custom `timeout` to 5000 ms on
  Gemini CLI, Qwen Code and Antigravity CLI. The installer now keeps your
  timeout for both HTTP and the stdio bridge. (#3187)

- Fixed the web UI opening a directory or returning 404 for Markdown links
  such as `[setup](guide#setup)` when the index points to `guide.md`. The
  link now opens that page and keeps the fragment. (#3188)

- Fixed the claude-mem importer ignoring `CLAUDE_MEM_DATA_DIR` when
  `--database` was omitted. It now finds the database where claude-mem does:
  the environment variable, then the data directory named in
  `~/.claude-mem/settings.json`, then `~/.claude-mem`. (#3180, #3189)

- Fixed Claude Code plugin detection and `ai-memory doctor` overlooking
  enabled plugins, disabled hooks, missing hook timeouts and the MCP entry in
  `.claude.json` when those files start with a UTF-8 byte order mark.
  (#3178, #3190)

- Fixed the Windows Git CLI fallback in `ai-memory bootstrap` failing before
  the first commit. It now collects the README, docs, and rules even when
  the current branch has no history. (#3179, #3191)

- Fixed the auto-improve structure scorer and both example scripts rejecting
  rules whose only body text starts with an issue reference or a hashtag.
  Lines such as `#123 tracks the migration` now count as prose. A
  `profile/_do_not_record.md` line such as `#codename` is now kept as an
  exclusion rule instead of being skipped as a heading. (#3181, #3192)

- Honored `ai-memory-relay flush --max-batches 0`. Pending events stay queued
  without sending a batch. (#3193)

- Honored `--json` for `ai-memory handoffs --expire-all --confirm`, which
  used to print a human-readable confirmation instead of the JSON report.
  (#3194)

- Kept a wiki directory named `(root)` separate from top-level pages in the
  web project sidebar, so it has its own folder link and page preview. (#3195)

- Fixed the Hermes upgrade notice suggesting a move that the server would
  refuse when an unrelated project in the destination workspace had the old
  name. The notice now suggests a temporary name free in both workspaces. (#3196)

- Fixed `ai-memory-importer document` rejecting an entire XLSX workbook
  when a blank shared-string cell used paired XML tags or an empty value.
  The cell now stays blank in its column. (#3197)

- Fixed `backup-agents --agents` for project files. OpenCode backups now
  include `AGENTS.md` once, and filtered backups include `.vscode/mcp.json`
  only when VS Code is selected. (#3198)

- Fixed `backup-agents` and `restore-agents` to use the active Claude Code
  MCP configuration at `$CLAUDE_CONFIG_DIR/.claude.json` when set. (#3199)

- Fixed `install-instructions` suggesting an unusable Claude Code import
  when the path to `AGENTS.md` contained spaces, and counting an import
  written with backslash folder separators (or `~\`) as loading `AGENTS.md`,
  which Claude Code does not do. (#3200)

- Fixed the PowerShell Docker wrapper losing the project scope or passing
  a Windows path into the container when the working directory or an agent
  path such as `CODEX_HOME` used a short name under home. (#3182, #3201)

## [3.8.0] - 2026-12-22

### Added

- Added `install-hooks --agent omp --capture-assistant` for a sanitized
  excerpt of the main Oh My Pi agent's final reply. As with Pi, the server
  must also enable `capture_assistant`. Off by default. (#3128)

- Added `llm_temperature` (`AI_MEMORY_LLM_TEMPERATURE`) to pin the sampling
  temperature on every LLM request, for OpenAI-compatible providers that
  accept only their default value. Unset, consolidation and bootstrap keep
  0.2 and the learning loop 0.1. Models that ai-memory already sends no
  temperature to, such as Claude 4.7 and later, are unaffected. Values
  outside 0.0 to 2.0 stop the server at startup. (#3116)
- Added a top-five context token estimate to retrieval benchmark reports and
  A/B comparisons, based on the titles and snippets of the first five results.
  (#2755)
- Added the `bedrock` LLM provider: Amazon Bedrock's Converse API, so usage is
  billed to an AWS account and AWS credits pay for it. It authenticates with a
  Bedrock API key in `AWS_BEARER_TOKEN_BEDROCK`, sent as a bearer token, so no
  AWS SDK or SigV4 signing is involved and no dependency was added.
  `AWS_REGION` (else `AWS_DEFAULT_REGION`) picks the `bedrock-runtime` host,
  and `llm_base_url` overrides it for a FIPS or VPC endpoint. The default
  model is GPT-6 Luna through its global inference profile
  (`global.openai.gpt-6-luna`); any Converse model or inference profile works
  as `AI_MEMORY_LLM_MODEL`. The sanitizer now
  also redacts `AWS_BEARER_TOKEN_BEDROCK=` assignments, which the generic
  `*_TOKEN` rule missed because the name ends in `_BEDROCK`, and short-term
  `bedrock-api-key-…` keys that appear on their own. (#3066)
- Added a **Show full observation bodies** link to the web session timeline.
  It appears when a page cuts an observation body at the default 4000
  characters and reloads the page at the 16384-character maximum. The timeline
  also accepts `body_max_chars` with the same bounds as the API, and paging
  keeps it. (#3056)
- Added `abstracts_embedded` to the `ai-memory embed` / `POST /admin/embed`
  report: the number of frontmatter `abstract:` vectors written. `embedded`
  counts body vectors only, so a live run that repaired just a missing
  abstract vector used to report zero work. (#3042)
- Added environment-addressed inbox mail. `memory_message_send` takes an
  optional `to_environment` label (`[a-z0-9][a-z0-9._-]{0,63}`, for example
  `laptop`), and only a `memory_message_pop` or `claimable_only` listing that
  declares the same `environment` claims or offers the message. The CLI
  declares the machine's new `[messaging] environment` key
  (`AI_MEMORY_MESSAGING__ENVIRONMENT`) unless `--environment` is given, and
  `message send --to-environment` refuses to report success when the server
  did not confirm the address. `/messages/*`, `/web` and the TS SDK carry the
  fields. The label is routing inside a project the caller may already pop,
  not proof of identity, and every existing claim guard still applies.
  Session-start notices do not count environment mail. Migration V128.
  (#3008)
- Added an optional `intent` to `memory_message_send`: `action_requested`
  when the sender asks the recipient to do something, `information` when it
  only reports. Any other value is refused. `memory_message_list` and
  `memory_message_pop` return it, and a message sent without it, or queued
  before this release, reads `intent: null`. The server stores the sender's
  label and never infers one. The CLI (`message send --intent`),
  `/messages/send`, `/web` and the TS SDK carry it too. Migration V127.
  (#2986)
- Added an experimental Android aarch64 (`arm64-v8a`, API 30) release asset,
  `ai-memory-android-aarch64.tar.gz` with its sha256, for Termux and other
  bionic userlands where the glibc `linux-aarch64` binary cannot start. The
  release workflow cross-compiles it with the NDK next to the other targets.
  It is a manual install: `install.sh` and `ai-memory upgrade` do not select
  it. (#3009)
- Added `rerank_candidate_chars` (`AI_MEMORY_RERANK_CANDIDATE_CHARS`, `1` to
  `8000`) and `rerank_candidate_window` (`AI_MEMORY_RERANK_CANDIDATE_WINDOW`).
  With them the `llm` and `rerank-api` rerankers judge up to that many
  characters of each candidate's page body, optionally preceded by the FTS
  snippet, instead of only the 600-byte snippet, so a fact far into a long page
  can still promote it. Both are off by default; the hits returned to clients
  keep their usual snippets, and other rerankers ignore the settings. (#3001,
  #3002)
- Added the `[messaging] inbox_capacity` server setting: how many pending or
  held messages one project inbox may hold, 256 by default and at most 4096.
  Lowering it keeps existing mail and only refuses new sends until the inbox
  drains. `memory_briefing` now returns `inbox_capacity` (`used`, `limit`, and
  a `warning` of `near_full` from 80%, `almost_full` from 95%, or `full`), and
  a refused send names the count and the capacity (#3011).
- Added `receipt_for` to `memory_message_list`: a session whose
  `memory_message_pop` response was lost passes the exact message id and gets
  `claimed_by_caller` with `claimed_at` only if that session, as the same
  operator, claimed it (or popped that broadcast), and `unknown` for every
  other case. The lookup is read-only, needs read access to the inbox, refuses
  a guessed scope like a pop, and never returns the body. The TS SDK adds
  `messages.receipt` (#3012).
- Added opt-in `include_lease_state` to `memory_briefing`: the response gains
  the server time `observed_at`, and each `recent_sessions` entry gains a
  `lease_state` (`current`, `expired`, `finished` or `unknown`) for the one
  managed run the session was linked to during that run, so a quiet session
  holding a valid lease reads differently from one whose run lapsed or
  finished. The read is owner-filtered and scoped to the briefed project,
  never picks between runs by timestamp, and leaves the default response
  unchanged. The TypeScript SDK exposes it as `includeLeaseState`,
  `observedAt` and `leaseState` (#3013).
- Added read-only `/api/v1` JSON routes for dashboard data that only the
  HTML pages showed: project and session token usage with the `calls_*`
  filters (`.../usage`, `.../sessions/{id}/usage`), a session's recorded
  retrievals (`.../sessions/{id}/retrievals`), search with the recall trace
  (`/api/v1/search/explain`), the root-only managed-workstream overview
  (`/api/v1/workstreams`) and pending inbox counts for every readable project
  (`/api/v1/inbox/pending-counts`). Each route keeps its web page's project,
  owner and root gates; the TypeScript SDK wraps them. (#3022)
- Added **JetBrains Junie CLI** (`junie`, alias `junie-cli`) support across
  the workspace: `AgentKind::Junie` and SQLite migration `V126`;
  `install-hooks` (`$JUNIE_HOME/config.json`, 7 nested matcher-free lifecycle
  events, opt-in `--capture-assistant` via `last_assistant_message`),
  `install-mcp` (`$JUNIE_HOME/mcp/mcp.json` HTTP without `"type"` or stdio
  bridge), `install-skills` (`.junie/skills` and `$JUNIE_HOME/skills`),
  `setup`, `setup-agent`, `uninstall`, `backup-agents` / `restore-agents`,
  `ai-memory run junie` (with `--brave` yolo mapping and `--session-id <id>
  --resume`), `doctor` / `backfill` read-only transcript export from
  `$JUNIE_HOME/sessions/<id>/events.jsonl` + `summary.json`, session token
  usage extraction from `SessionCostTrajectorySnapshotEvent`,
  `memory_install_self_routing` guidance, Web UI display label, and
  `JUNIE_HOME` forwarding in the Docker wrappers. (#2961)
- Added an optional `pinned` argument to `memory_patch_page`. It pins or
  unpins an existing page in the same conditional write as any edits, and
  `edits` may be empty when it is set. Pinning was only possible through
  `memory_write_page`, which replaces the page, so a client had to re-send
  every metadata key to flip the pin and could drop keys it did not know. An
  always-pinned `_slots/` page refuses `pinned: false`. (#2959)
- Added the `rerank_overfetch` setting (`AI_MEMORY_RERANK_OVERFETCH`, `1` to
  `3`) for how many candidates the reranker scores per requested hit. It was
  fixed at 3, so a slow reranker could only be bounded by its timeout, which
  discards the whole pass. Lowering it returns the same number of hits from a
  narrower pool. `memory_query` with `explain=true` now reports how
  many were selected as `timings.rerank_candidates`. The default stays `3`. (#2984)
- Added `rerank_llm_format` (`AI_MEMORY_RERANK_LLM_FORMAT`) for
  `reranker = "llm"`. The default `indexed` keeps the current reply, one
  `{candidate, relevance}` object per candidate; `array` asks the model for one
  number per candidate in prompt order, which generates fewer tokens on
  self-hosted chat models. A reply with the wrong count or a value outside
  `[0, 1]` keeps the pre-rerank order. It is opt-in until its ranking quality
  has been compared on real queries. (#2985)
- Added `[retrieval] vector_min_cosine`, an opt-in similarity floor for the
  vector streams. The streams had no floor, so once any page had an
  embedding they answered every query; setting the floor (for example
  `0.5`) drops vector hits below it from RRF fusion while leaving lexical
  matches alone. It ships inert at `0.0` because the right value is
  corpus- and model-specific and must be measured on your eval set. (#2938)
- Added the `embedding_timeout_secs` setting (`AI_MEMORY_EMBEDDING_TIMEOUT_SECS`)
  for the per-request timeout of the HTTP embedders (`openai`, `openai-compat`,
  `voyage`, `google`, `copilot`). They used a fixed 120 seconds (300 for
  `copilot`) that no setting changed. Unset keeps those defaults. (#2922)
- Added local rendering of Mermaid flowchart, sequence, class and state
  diagrams in wiki pages, with expandable source and a code fallback for
  unsupported diagrams, including any with non-ASCII text. (#2908)
- Added `--apply` support to `install-hooks --agent hermes` and
  `install-mcp --client hermes`. Both commands can add missing entries to
  the profile's `config.yaml` with a backup. Hermes still handles hook
  approval. (#2827, #2853)
- Inbox mail can be broadcast to every session of the recipient project.
  `memory_message_send` takes `broadcast: true` (CLI `message send
  --broadcast`, `/messages/send` `broadcast`), optionally with `to_agent` to
  reach only that harness's sessions; `to_session` is refused with it. Each
  session pops a broadcast once, and the message stays pending for the others
  until it expires or its sender cancels it, so pairing it with `expires_at` is
  recommended. A pop that names no session cannot claim it. Listings mark it
  `broadcast: true`, and a session recorded in the project also sees
  `claimed_by_caller`. `claimable_only` and the inbox notice drop a broadcast
  the session already popped, and `/web` and the CLI label it. The send result
  echoes `broadcast`, and the CLI names the queued message and the cancel
  command when an older server ignored the flag. V125 adds the column and a
  per-session receipt table whose rows leave with their message or session.
  (#2855)
- `memory_message_list` takes `claimable_only: true` (CLI `message list
  --claimable-only`, `GET /messages?claimable_only=true`) to list only the
  inbox mail the calling session could pop: shared mail, mail for its harness
  and mail for its session. The server filters with the pop's own claimant and
  claim rule, so the list and the pop cannot disagree. Static clients pass
  `agent` and `session_id` (CLI `--agent`, `--session`) as on a pop, and a
  session they cannot claim as is refused the same way. The response echoes
  `claimable_only: true`, and the CLI refuses an older server's unfiltered
  answer. (#2856)
- Inbox messages can expire. `memory_message_send` takes an optional
  `expires_at` (CLI `message send --expires-at`, `/messages/send`
  `expires_at`), an RFC 3339 instant or a `YYYY-MM-DD` date meaning the end of
  that day in UTC, as for pages. A past or unparseable value is refused and
  nothing is queued. From that instant the message is left out of
  `memory_message_list`, the CLI listing, `/web`, `memory_briefing`'s pending
  count and the inbox notices, no longer counts against the 256-message inbox
  bound, and is skipped by a queue pop; a pop by id is refused with
  `message_expired` (HTTP 409). The next forget sweep of the recipient project
  deletes it and reports it as `expired_messages`. Listings show each
  message's `expires_at`. V124 adds the nullable column, so existing mail never
  expires. (#2857)
- Made the auto-improve session review output limit configurable with
  `[auto_improve] max_output_tokens` on the server. It still defaults
  to 16,000 tokens for manual and scheduled reviews. (#2872, #2877)
- Added `reranker = "gemini-decisions"` (`AI_MEMORY_RERANKER=gemini-decisions`),
  a post-fusion reranker that scores up to 30 `memory_query` candidates in one
  call to Google's Gemini Decisions API (`gemini-decision-1`), with
  `GEMINI_API_KEY` or `GOOGLE_API_KEY`. It needs no generative provider. The
  query and bounded candidate titles and snippets go to Google, so it is off
  unless configured. The key is sent only to
  `generativelanguage.googleapis.com` or a named `[rerank_endpoint]` gateway,
  with no proxy, redirects or retries and capped request and response sizes.
  Scores map to `[0, 1]`, so `min_relevance` still applies. (#2836)
- MiniMax Code (`mcode` 0.8.3, alias `minimax-code`) is a supported agent.
  `install-mcp --client mcode` merges an HTTP entry into the `mcpServers` map of
  `<data dir>/mcp.json` (`$MINIMAX_DATA_DIR`, else `~/.minimax`), or the
  session-less stdio bridge for a token-file install. `install-hooks --agent
  mcode` installs a local plugin, `<data dir>/plugins/ai-memory/`, whose nine
  native `ai-memory hook` handlers mcode enables on its own and runs in the
  TUI, `mcode exec` and `mcode acp`. Capture exclusions cover both mcode's
  Claude Code tool names and its own lowercase ones, missing `cwd` falls back
  only to `MINIMAX_PROJECT_DIR`, `SessionStart` delivers the prior handoff,
  `setup` and `backup-agents`/`restore-agents` cover the relocated data
  directory and plugins, and `uninstall` removes the MCP entry and prunes the
  owned plugin directory, also after an upgrade: a re-run of `install-hooks`
  keeps the prior plugin files under ai-memory's data dir
  (`backups/mcode-plugin/`), not inside the plugin. mcode fires `SessionEnd`
  only on archive or after 30 idle minutes, so `finalize-session --agent
  mcode` closes a finished session.
  Sessions record the new `mcode` agent kind (V123). (#2816, #2828)
- Generated `sessions/<id>.md` wiki pages now prefer the session's scoped
  harness thread name (`_ai_memory_session_name` and the Codex session index,
  #1948) for their title and leading `# ` heading across rule-based synthesis
  and LLM session consolidation. A delayed rename with a newer `updated_at`
  refreshes an already-generated `sessions/<id>.md` title while preserving LLM
  prose and citations on consolidated pages, duplicate names disambiguate with
  `(session <short_id>)`, agent-curated (`consolidated_by: "agent"`) pages stay
  untouched, and unnamed sessions keep the prompt-derived fallback rules. A
  rename that OpenCode or Antigravity reports on a turn-checkpoint `stop`
  arriving after the session ended refreshes the page too. (#2805, #2815, #2825)
- `memory_write_page` and `memory_write_pages_batch` now accept a checkout
  directory (`cwd`). A write that names no destination goes to the project
  that checkout belongs to instead of the active project, using the same
  lookup as manual handoffs: the match is authorized like a named project and
  an ambiguous match is refused before writing. When the `cwd` matches no
  checkout, `memory_write_page` keeps using the active project, but
  `memory_write_pages_batch` refuses and writes nothing, so a bulk import never
  lands in a stale active project. Static MCP clients still pass `workspace`
  and `project` on every project-scoped call. (#2705)
- Added `disconnect-profile` for confirmed, digest-bound removal of standalone
  wiring from one exclusive relocated Claude profile on macOS and Linux, with
  private recovery files and no service, credential, or memory-data cleanup. (#2736)
- `ai-memory message purge --older-than-days N [--workspace W [--project P]]
  [--confirm]` deletes claimed and cancelled agent messages that finished at
  least N days ago; pending and editing messages are never touched. Without
  `--confirm` it only reports, per project, how many messages it would remove
  and how many stay, and marks a project the purge would leave without mail.
  Cancelling a message now records `cancelled_at` (V119), so cancelled mail ages
  from its cancellation; mail cancelled earlier falls back to its creation
  time. Backed by the root-only `POST /admin/messages/purge`. (#2694)
- A message can now be addressed to one session as well as to a harness:
  `memory_message_send` takes an optional `to_session` (`ai-memory message
  send --to-session`), and only that session can claim the message, by queue
  pop or by id. The session must already be registered in the recipient
  project and visible to the sender; an unknown session, one in another
  project and another operator's session are refused with the same error and
  nothing is queued. A session-aware client pops as its own session; a static
  client passes `session_id` to `memory_message_pop` (`ai-memory message pop
  --session`). `memory_message_list`, the CLI listing and the `/web` inbox show
  the addressed session, and the inbox notices count only mail the receiving
  session can claim, and a `message_send` admission webhook receives it as
  `ctx.to_session`. Stored as `agent_messages.to_session_id` (V120); mail
  sent earlier has none and is claimed as before. A named session claims as
  its recorded harness over `/messages/pop` and its `claimable_only` listing
  too, as `memory_message_pop` does, so a declared `agent` cannot collect
  another harness's mail for it.
  (#2745, #2760, #2920)
- A repository can now also read shared projects. Set `[recall] extra_scopes =
  "default/org-context, default/org-deploy"` in `.ai-memory.toml` and every
  hook client records the list on the project at session start, when the
  session's caller has Write access to it. A single-project `memory_query`
  then searches each listed project the caller may read through the normal
  ranking and marks those hits `scope: "extra"` with their workspace and
  project. A missing or forbidden name is skipped without an error and without
  saying which, and explicit `scopes`, `global` and `as_of` ignore the list.
  `[briefing] include_extra_scopes = true` adds the shared projects' pinned
  and `_rules/` pages to the brief, using at most a quarter of `max_chars`.
  Existing projects store no list, so nothing changes until a marker sets one.
  (#2696)
- A first-party Hermes memory-provider plugin (`companions/ai-memory-hermes`).
  It stores a Hermes session's memory in a remote ai-memory server over HTTP,
  so a containerized Hermes needs no co-located binary: recall and the session
  brief over the read-only `/api/v1` API, turn and lifecycle capture over
  `POST /hook`. Its one dependency is `httpx`. Install the plugin from the
  source tree with `python -m pip install ./companions/ai-memory-hermes`. (#2183, #2673)
  `POST /hook`. Its one dependency is `httpx`. Install the plugin with
  `python -m pip install ai-memory-hermes` once its first release is on PyPI,
  and until then from the source tree with
  `python -m pip install ./companions/ai-memory-hermes`. A
  session uses the project the native hooks use for the same checkout: explicit
  settings, then `.ai-memory.toml` and home routes, then the git remote
  (`acme-api`), then the folder name. Builds installed from the source tree
  earlier always used the folder name; when history stays behind under it, the
  plugin logs the exact lossless commands and moves nothing itself. (#2183, #2673)
- `ai-memory doctor` now reports installed Claude Code settings hooks that
  carry no bounded timeout. An install made before `install-hooks` wrote one
  leaves every event on the harness's 600-second default, which no other
  signal shows (#2621).
- Added Argentine Spanish (`es-AR`) as an interface language for the web UI
  and human CLI output. Select it with `--language es-AR`,
  `AI_MEMORY_LANGUAGE=es-AR`, `language = "es-AR"` in `config.toml` or the web
  language selector. Any Spanish browser or locale tag (`es`, `es-MX`,
  `es_ES.UTF-8`) gets the same catalog. Confirmation prompts now accept
  `si`/`sí` next to `y`/`yes` and `s`/`sim` in every language. The bundled web
  guides stay in English under `es-AR`. (#2566)
- `ai-memory doctor` now explains why a Claude Code agent that ran here
  captured nothing under an SDK/ACP host (OpenBot, ACP) launched with
  `--setting-sources` excluding `user` (or `CLAUDE_AGENT_SDK_*`): user-level
  hooks and the plugin do not load, and it points to a project-scope install
  into the launch folder. The install cookbook documents the full setup using
  `--config-file <launch-dir>/.claude/settings.local.json` plus a
  `.ai-memory.toml` marker. (#2670)
- `ai-memory-importer external-conversation` gained `--no-consolidate`, which
  sends `consolidate=0` so the server skips LLM consolidation for that import.
  A timer that re-imports a growing conversation previously requeued
  consolidation of the whole session on every run; run the timer with
  `--no-consolidate` and consolidate once by running without it. The flag is
  additive and off by default. (#2672)
- `embedding_fallback_api_key_envs` lists environment variables with reserve
  API keys for the configured embedding provider. When a key reports exhausted
  credit, quota or a rate limit, the next key embeds with the same provider,
  model and dimension, so stored vectors stay valid and a depleted key no
  longer leaves new pages without a vector. A set-aside key is probed again
  after `llm_quota_cooldown_secs`, or after the provider's reset hint when that
  is longer. The list is empty by default. (#2746)
- `ai-memory-importer external-conversation` accepts an optional per-message
  `author`, so an imported group chat keeps who said what instead of
  collapsing every message to the importing client. The author is one line of
  at most 128 bytes, is scrubbed like the message content, and is stored as an
  `<author>: ` prefix on the message text. It is display text only, never an
  ai-memory user or a page's `author_id`. Messages without it import exactly
  as before, with unchanged ingest keys. (#2681)
- Prebuilt `ai-memory-importer` archives now ship in each GitHub release next
  to the server archives for Linux (`x86_64`, `aarch64`) and macOS (`aarch64`,
  `x86_64`), each with a `.sha256` checksum, so a cron/timer host no longer
  needs a Rust toolchain to follow upgrades. The importer also resolves its
  bearer token like the CLI: `AI_MEMORY_AUTH_TOKEN`, then a new
  `--auth-token-file`, then `<--data-dir>/auth-tokens/default` (#2671).
- `ai-memory write-page --allow-text <text>` keeps reviewed text from
  redaction for that one write, such as a note that says
  `git credential = keychain helper`, which the auth-header pattern would
  otherwise store as `[REDACTED:auth_header]`. Each entry (up to 16 distinct
  entries of 4–256 bytes with at least one ASCII letter or digit and no
  control characters) works like a `[sanitize].allowlist` entry during that
  request only, so later writes and patches (`memory_patch_page`,
  auto-improve, consolidation, `restore-page`) run normal sanitization across
  the page. A private key is never exempted, an invalid entry or one that does
  not reduce the page's redaction count refuses the write with 422, and the
  page's checkpoint records what was kept. Only the CLI and root-authenticated
  `POST /admin/write-page` (`allow_text`) accept it; MCP tools and hooks do
  not. (#2704)
- The `/web` page view gained **Copy markdown** and **Download .md** next to
  its history link, so a page can be sent to someone who has no access to the
  server. Both hand over the page's markdown source; Copy appears only where
  the browser allows clipboard access (HTTPS or a loopback address). (#2715)
- `memory_handoff_list` can now read handoff history without claiming
  anything. `state` picks `open` (the default, so existing callers see no
  change), `accepted`, `expired` or `all`; accepted rows carry the receiving
  `accepted_by_session`. `accepted_by_session` also works as a filter applied
  before the limit, `metadata_only=true` drops the summary, questions, steps,
  files, cwd and owner fields, and `after` with the returned `next_after` pages
  through the full history until `has_more` is false. The owner filter applies
  in every state, so another operator's accepted or expired handoffs stay
  hidden like their open ones. The `/api/v1` handoff listing now includes
  `from_session_id`, `accepted_by_session` and `accepted_by_agent`, and the
  TypeScript SDK adds `handoffs.history`. The tool count stays 27 (#2733).
- `AI_MEMORY_LINEAGE` keeps an automatic handoff inside the conversation that
  left it when one folder hosts several at once. A launcher sets it per
  conversation; the session keeps the first key its hooks send, its automatic
  handoff carries it, and session start delivers an automatic handoff, names a
  cut-off session or shows a recovery snapshot only within the same lineage.
  Older automatic batons in the same directory are also expired only within
  it. Sessions without the variable see each other's handoffs exactly as
  before, so existing installs are unchanged, and manual handoffs stay
  project-wide. A key is 1 to 128 characters of `A-Za-z0-9._:-`; an invalid
  one is ignored with one stderr line. The native hook, the shell and
  PowerShell bundles and the generated TypeScript plugins all forward it;
  migration V121 adds the nullable column (#2702).
- `ai-memory run --jail=protect-git-metadata` passes ai-jail 3.8.0's
  `--protect-git-metadata`, which stops the agent writing `.git/hooks`,
  `.git/config`, `config.worktree` and `.gitmodules` while objects, refs and
  the index stay writable. The toggle only switches the protection on: it is
  not a checklist row, and `--jail=no-protect-git-metadata` is refused, so a
  jailed run never turns off a protection the user's own ai-jail config
  enables. An older ai-jail gets the usual "needs ai-jail 3.8.0" error. (#2761)
- `reranker = "rerank-api"` reranks `memory_query` candidates through any
  Cohere-style `/rerank` endpoint (Cohere `/v2/rerank`, Jina, vLLM, OpenRouter
  `/api/v1/rerank`). It sends `model`, `query`, the bounded title and snippet
  of each candidate as `documents`, and `top_n`, and reads
  `results[].index` and `relevance_score`. A new `[rerank_endpoint]` table
  names the `url`, `model` and `api_key_env`; nothing is inferred, and a
  missing piece refuses `ai-memory serve` startup. The credential goes only
  over `https` or to a loopback IP over `http`, never through a redirect or
  an inherited proxy. Scores must lie in `[0, 1]`, so `min_relevance` works
  with them; raw logits, a missing, duplicate or out-of-range index, a
  timeout or an HTTP error keep the fused order. Calls share the foreground
  LLM slots and appear in the `rerank` workload row (#2764).
- `reranker = "decisions-choice"` can now go through a gateway. With a
  `[rerank_endpoint]` table it posts to that URL, path included, sends only
  the credential `api_key_env` names, and accepts a response that names a
  different model than the requested alias, logging the resolved name.
  Without the table the backend behaves exactly as before: `OPENAI_API_KEY`
  goes only to `https://api.openai.com` and the response model must match
  `llm_model` (#2765).
- `ai-memory run` accepted `qwen` (aliases `qwen-code`, `qwencode`) and managed
  Qwen Code as a workstream harness, starting fresh sessions with a generated
  `--session-id` and resuming returning ones with `--resume <id>`. Prompts as
  typed, visible assistant text, and tool calls and results were imported
  read-only from Qwen Code's session store, wherever `QWEN_RUNTIME_DIR`, the
  settings' `advanced.runtimeOutputDir`, or `QWEN_HOME` put it, limited to the
  exact checkout. The first managed launch wired Qwen Code's hooks and MCP, and
  `install-hooks`, `install-mcp`, `setup`, `backup-agents`, `restore-agents`,
  `doctor`, and transcript backfill followed `QWEN_HOME`. Verified against
  Qwen Code 0.29.6. (#2771)
- Added an offer for manual handoffs of uncertain origin at a managed session
  start. When a handoff records no source session, its `cwd` lies outside the
  project, and its project was guessed or never recorded, `ai-memory run` now
  announces its id and leaves it open instead of claiming it. Migration V129
  records whether a new handoff's project was guessed. Handoffs written before
  the upgrade may need one accept by id. (#2620)

### Changed

- Hermes hooks route each gateway session to its own project. Hermes 1.0 runs
  every session's hooks from one resident gateway and gives them the gateway's
  directory, so all sessions landed in one project. The hook now reads the
  directory Hermes recorded for the session id from that profile's `state.db`.
  The read is read-only, limited to 100 ms, and refuses a store linked from
  outside the Hermes home. A recorded directory takes precedence over
  `TERMINAL_CWD` and over a profile's marker, unless it is just the user's home,
  the Hermes home or the filesystem root. Without one (messaging chats), or if
  Hermes changes its schema, routing works as before. Observations already
  filed under the gateway's project stay there. (#2827)
- Published BuildKit SLSA provenance attestations (`mode=min`) for the amd64
  and arm64 container images, so each image digest records the workflow,
  repository and commit that built it. The attestations are unsigned and sit
  in the image index as an extra `unknown/unknown` entry; `docker pull` of the
  version and `latest` tags works as before. (#2860)
- `llm_reasoning_effort` (`AI_MEMORY_LLM_REASONING_EFFORT`) now also applies
  to `gemini` and `vertex`, including when they serve as a fallback or
  per-task provider; before #2835 they ignored it. It maps onto
  `generationConfig.thinkingConfig`: Gemini 3 and 4 models get a
  `thinkingLevel` clamped to the levels each model accepts, and Gemini 2.5
  models get a `thinkingBudget` (`1024`, `8192` or `24576`). `none` keeps
  thinking off wherever the unset default already does (`thinkingBudget: 0` on
  2.5 Flash and Flash-Lite and on 3.5 and 3.8 Flash), models with no known
  thinking levels get no `thinkingConfig`, and response parts marked
  `thought: true` no longer mix into structured output. An install that sets
  `high` for another provider now has Gemini thinking at `HIGH` (or a
  24,576-token budget on 2.5) too. Thinking tokens count against the output
  limit, so unset the key or raise the output limit if structured calls come
  back truncated. (#2835)
- The `ai-memory-durable-pages` skill no longer pins every architectural
  decision it records. It pins one only when the user asks or when the
  decision is a standing rule for every session, and a superseded decision is
  rewritten without its pin. Every pinned page loads into each session's
  starting context, so a project with many decisions filled it. Run
  `ai-memory install-skills` (or update the plugin) to get the new skill.
  Decisions pinned before stay pinned until `memory_patch_page` with
  `pinned: false` unpins them. (#2959)

### Fixed

- Updated the vendored Git bindings to `git2` 0.22 for RUSTSEC-2026-0706. (#3137)
- Kept PowerShell hooks from selecting the checkout of a nested tool call
  when an event is truncated or has no checkout of its own. (#3123, #3127)
- Forwarded the Vertex AI variables (`GOOGLE_APPLICATION_CREDENTIALS`,
  `GOOGLE_CLOUD_PROJECT`, `GOOGLE_CLOUD_LOCATION`, `CLOUDSDK_CONFIG`) through
  the Docker wrappers, so `llm-test`, `setup` and `doctor` see a Vertex setup
  from the host. On Windows the two paths are mapped into the helper. (#3122)
- Said which server a kept MCP bridge points at when `ai-memory run` keeps it
  instead of rewriting it with an environment token, and the configured server
  URL differs. The bridge used to keep the old `--server-url` silently. (#3125)
- Imported PPTX decks with the Open XML SDK's unnumbered slide and notes
  parts. The importer previously accepted only numbered part names. (#3131)
- Preserved wiki page title anchors in the web viewer when the matching
  Markdown heading was hidden to avoid repeating the title. (#3133)
- Preserved column filters on parenthesized searches such as `title:(alpha
  OR beta)`. Grouped searches keep their column scope across all terms.
  (#3134)
- Fixed `ai-memory check-diff` panicking when a pipeline closed stdout
  early, in both text and JSON output. (#3132)
- Fixed two `ai-memory run` sessions on one server reading and writing each
  other's memory. MCP calls that name no scope now go to the project the run was
  launched in, whichever project was active last and also after Claude Code's
  `/clear`. This covers Codex over direct HTTP, whose session id is now read
  from the metadata it sends on each tool call, OpenCode 2, and Claude Code or
  Muse through the session-aware bridge. An explicit scope still wins, the scope
  is authorized as usual, and an unmanaged Codex whose hooks publish its session
  now resolves to its own project too. A static HTTP entry that names no
  session, such as Claude Code without the bridge, is not covered. (#2620)
- Kept the Hermes upgrade warning visible when an earlier session for the
  same checkout falls outside the newest 100 sessions in its old project. The
  scan stops after 2,000 sessions so a busy project cannot slow Hermes's
  start. (#3082)
- Fixed `memory_message_send` and `/messages/send` accepting an empty or
  whitespace-only `to_environment` and queuing the message as shared mail
  any client could claim. An explicit blank label is now refused and nothing
  is queued; an omitted or `null` field still sends shared mail. (#3045)
- Fixed `memory_message_send` and `/messages/send` accepting an empty or
  whitespace-only `to_session` and queuing the message as shared mail any
  session could claim. An explicit blank is now refused and nothing is
  queued; an omitted or `null` field still sends shared mail. (#3108)
- Fixed the Hermes provider silently treating a redirect from `/hook` as a
  successful capture. The client now requires a 2xx response and logs the
  redirect without replaying the event. (#3083)
- Fixed registration of the Hermes memory provider and restored prompt
  capture and prefetch on the Hermes worker. Queued prompts keep their
  original session ID when Hermes switches sessions. (#2183, #3027)
- Fixed startup failures when `AI_MEMORY_MESSAGING__ENVIRONMENT` held a
  label such as `001`, `1.2`, or `true`. The CLI now preserves the exact
  label, including leading zeros, when claiming messages. (#3008, #3050)
- Forwarded `QWEN_HOME`, `QWEN_RUNTIME_DIR`, `AI_MEMORY_MESSAGING__ENVIRONMENT`,
  `AWS_BEARER_TOKEN_BEDROCK`, `AWS_REGION` and `AWS_DEFAULT_REGION` through
  the POSIX and PowerShell container wrappers. Commands that run in the
  helper container ignored them: `install-mcp` and `uninstall` used `~/.qwen`
  while `install-hooks` followed `QWEN_HOME`, `doctor`, `backfill` and
  `setup` looked for Qwen Code sessions in the default folder, `message pop`
  declared no environment label, and the Bedrock provider reported a missing
  key. (#3114, #3115)
- Filtered out expired messages before paginating pending mail in the web
  inbox and outbox. A page of expired mail could hide a live message even
  when the notification count showed one waiting. Full history keeps expired
  messages until the next forget sweep. (#2857)
- Stopped stale inbox tabs from starting an edit after a message expired.
  The web history marks the message as expired and the next forget sweep can
  still remove it. Edits already in progress remain available. (#2857, #3024)
- Preserved the later cooldown deadline when overlapping embedding requests
  fail on the same API key, so a shorter retry hint does not send traffic
  back to the key early. (#2776)
- Paged Qwen transcript imports in bounded pages like the other native stores,
  keeping Qwen `@` prompt command labels across page splits. (#2814)
- Stopped `message send --expires-at` from reporting success when an older
  server queued the message without an expiry. The CLI now reports the
  queued ID and how to cancel it, and rejects invalid or past dates before
  sending. Ordinary sends keep their existing response. (#2857)
- Stopped `message send --to-session` from reporting success when an older
  server ignored the address and queued mail any session could pop.
  `/messages/send` now returns the stored `to_session`, and the CLI reports
  the queued ID and how to cancel it when the server does not confirm the
  address. Sends that name no session keep their existing response. (#3112)
- Restored the original page text in Hermes recall. Snippets now keep
  comparisons, quotes and literal markup instead of feeding HTML entities
  such as `&amp;` to the model. (#3084)
- A `reindex` that failed partway through (for example on a page with malformed
  frontmatter) no longer leaves workspace and project rows in the live store
  that then block the retry after the input is fixed. The rebuild is now staged
  in a scratch database beside `db/` and published into place only on success,
  so a failed run leaves the live store clean and a corrected retry starts
  fresh. (#2658)
- Kept expired mail eligible for the recipient's forget sweep. Cancelling
  by ID or clearing the outbox used to count expired messages as cancelled
  and move them into history instead. (#2857)
- Fixed broadcast receipt lookups returning a claim time after cancellation
  or expiry. They now return `unknown` even before the next purge. (#3012, #3028)
- A periodic re-import of an external conversation no longer re-duplicates the
  transcript once its ingest keys age past the 30-day ordinary-key TTL. The
  importer now asks the server to retain each event's ingest key for the
  imported session's lifetime (`ingest_retain=1`), so the sweep keeps it and a
  later unchanged replay is still deduplicated. Keys written by an earlier
  importer are upgraded to retained in place the first time the new importer
  re-imports, so existing installs see no duplication on upgrade. (#2626)
- Made `ai-memory-eval` benchmark reports name the CPU on macOS and Windows,
  where the hardware line read `unknown cpu`. The thread count still reflects
  the CPUs the run was allowed to use. (#3057)
- Wiki pages whose frontmatter continues a quoted value on a line indented
  no further than its key, or behind a tab (`title: "first` then `second"`),
  index again with the value `serde_yaml` gave them (`"first second"`).
  serde-saphyr 1.x refused these pages; serde-saphyr 3 reads them as libyaml
  did. Frontmatter written by ai-memory no longer leaves trailing spaces on
  the blank lines of a multi-line value. (#2850)
- Sped up native session scans in `ai-memory doctor` and `ai-memory run`.
  Validating each session ID used to recompile the same built-in patterns
  for every transcript. (#3107)
- Fixed a panic in `ai-memory doctor`, `ai-memory run` and `ai-memory show`
  when an agent updated a transcript or project folder while the command was
  sorting them. Each scan now reads every timestamp once, so an active writer
  cannot change the sort order. (#3096, #3101)
- Fixed `ai-memory run gemini` and `backfill --session` missing a linked
  Gemini CLI session after 2,000 newer transcripts accumulated across projects.
  The lookup now checks the short ID in the filename first and still verifies
  the full session ID and checkout. (#3105)
- Fixed the shell hooks taking `cwd` or `workspace_roots` from tool input or
  output when it appeared before the event's own path. Only top-level fields
  now select the checkout, regardless of key order. (#3099)
- Fixed the opt-in file index recording the wrong file for Pi reads such as
  `@src/report.txt` when both `src/report.txt` and `@src/report.txt` exist.
  Pi opens `src/report.txt` in that case. OMP still prefers the literal path. (#3085)
- Fixed `ai-memory init --force` reporting the download for the old config.
  The notice now reflects the replacement file and any embedding settings
  supplied by the environment. (#3079)
- Fixed `ai-memory setup --web --absolute-paths` ignoring the flag when
  applying the plan. The wizard now installs hooks with absolute paths just
  like terminal setup. Without the flag, portable paths still use `$HOME`. (#3081)
- Honored `--path` in `ai-memory read-page` when the ignored positional query
  is empty or whitespace-only. (#3093)
- Preserved the server's file path indexing counters and their start time
  in `ai-memory status --json`. Older servers that omit them still produce
  the same output. (#3103)
- Kept native memory paths, file counts and capture status visible in
  `ai-memory doctor` when run from a subdirectory with no coverage row
  for the agent. The JSON report already included these stores. (#3104)
- Fixed `ai-memory continue` skipping an unchanged checkout after
  `rename-project`. The local link and the saved project binding now follow
  the new name, keyed by the renamed project's ID. A checkout renamed with an
  earlier release relinks after one `ai-memory run` in it, and `continue` now
  says so. (#3087)
- Stopped `ai-memory run` from auto-wiring inside `ai-jail`. Its private home
  is not the harness's config home, and with an `[auth]` token only in the
  environment, the rewrite could replace an `mcp-bridge` entry in a config
  mounted with `--agent-state` by a static HTTP entry holding the token.
  Jailed launches now skip auto-wiring, and `ai-memory run --jail <harness>`
  says when that harness still needs wiring with an unjailed run. Auto-wiring
  also no longer replaces an `mcp-bridge` entry with one that would hold a
  token. (#3097)
- Fixed `ai-memory-eval retrieval` trying to copy a local model after a
  server override disabled embeddings. Model setup, caching and the report
  now follow the selected provider on each side of an A/B run. External
  providers report `external-embeddings`. An empty provider is rejected. (#3086)
- Kept project and workspace names in `memory_lint` findings for declared
  contradictions. When several projects used the same page path, a missing
  target in another project could make a local page look missing too. (#3088)
- Repaired the Fedora system service link and the Portuguese install guide
  link to running without Docker. (#3089)
- Omitted generated slide numbers from PPTX speaker notes. A slide with no
  text or notes no longer imports its slide number as speaker notes. (#3090)
- Kept words together when importing DOCX files with phonetic guides. The
  importer now reads the base text without inserting the pronunciation of
  each character into the middle of the word. (#3106)
- Honored the web search's All projects selection when an empty `scope`
  appears alongside older `workspace` and `project` query parameters. (#3091)
- Corrected wikisync diff previews at the end of a file, preserving real blank
  lines and reporting final-newline-only changes separately. (#3092)
- Kept leading emphasis, CLI flags and `#123`-style prose intact in profile
  statements, and stopped reading code blocks as statements. (#3110)
- Refreshed the Docker image's pinned Debian base, picking up the current
  Bookworm security updates. (#3078, #3080)
- Kept each `/web/inbox` tab's own default state filter when switching
  between Received and Sent; an explicit `state` filter still carries over.
  (#3111)
- Fixed `ai-memory run opencode` losing assistant replies and tool calls on
  OpenCode 2.6 and later, which store them in a `session_part` table the
  importer did not read. Replies skipped by an earlier import are not added to
  the ledger afterwards. (#3138)
- Fixed `ai-memory run opencode` on OpenCode 2 starting without the previous
  harness's context, and other OpenCode sessions having their events refused.
  The shared background service kept reporting the run that had started it.
  Managed launches now use a private `--standalone` server unless you pass
  `--server`, and the plugin ignores a run id inherited by the shared service.
  Restart a running service with `opencode service restart` after upgrading. (#3138)
- Fixed `ai-memory run agy` leaving Antigravity's prompts, replies and tool
  records out of the workstream, so the next harness started without them. (#3138)
- Fixed capture stopping after an in-app `/clear` in a managed `agy` session.
  The run now follows the new conversation and keeps both, while an `agy -p`
  started by the agent still cannot take the run over. Upgrade the server and
  the client together. (#3138)
- Fixed a resumed harness opening without what the other harnesses did since,
  in `ai-memory run`. A pending handoff its ended session could not claim also
  withheld the workstream history, and Antigravity asked for that history only
  once per conversation. (#3138)
- Fixed Claude Code receiving no workstream history when it did not fit whole in
  its 10,000-character hook limit. It now gets the newest messages. A long
  message is shortened in the middle, there and in the stored index, so the
  point where the work stopped is kept. (#3138)
- Fixed `ai-memory run codex` reporting to another run when Codex's shared
  background daemon had been started by a managed launch that was still open.
  Managed interactive launches now add `--no-daemon` when the installed Codex
  supports it, unless you pass `--remote`. Those sessions are not reachable
  through the daemon's remote control. (#3138)

## [3.7.8] - 2026-12-21

### Fixed

- Captured new Antigravity conversations started by `ai-memory run` from a
  checkout reached through a symlink (for example `~/Projects` pointing at
  another disk). The run records the real directory while Antigravity reports
  the symlinked one, so in a run bound to a project ID the server refused every
  event of a new conversation, and `ai-memory status` only counted them as
  `invalid`. Resumed conversations were not affected. Hooks now also send the
  directory's real path when it differs, used only for the run's own check:
  project routing and `[capture] ignore_paths` still see the reported path.
  Upgrade both the client and the server.

## [3.7.7] - 2026-12-21

### Fixed

- Redacted single-quoted secrets whole. `DB_PASSWORD='two words'` lost only its
  first word and stored the rest, and a compact Python or Node dict lost every
  field after the secret. A value now ends at its closing quote, `\'`, `'\''`
  and text glued to the quote included, also when the command is stored inside
  JSON. (#3071)
- Refused `from: "default"` in `POST /admin/merge-workspace` with `422`, as
  `/admin/rename-workspace` already did. When `default` held no `_global` or
  private profile yet, the merge moved its projects out and deleted and
  tombstoned it, although hook capture and profiles find it by that name.
  Merging another workspace into `default` still works. (#3074)
- Read page titles from every CommonMark `#` heading: with 1-3 leading spaces,
  a tab after the `#`, or closing `#`s (`# Title ###`), which used to end up in
  the title. An empty heading such as `# ###` is skipped. `/web`, the duplicate
  page check and the importer read titles the same way, and a page indexed
  under the older title still shows its heading once. (#3073)
- Named the local embedding model download before it happens. `ai-memory setup`
  (terminal, `--plan --json` and `--web`), `ai-memory init` and the macOS menu
  bar app now say which model the next server start downloads, its approximate
  size and source, that no user data is sent, and that
  `embedding_provider = "none"` turns it off. Nothing is shown when no download
  will happen. `docs/windows.md` now also describes what `setup` does on Windows
  in terms an antivirus administrator can check. (#2772)
- Removed the setup examples for twelve third-party AI gateways from the install
  and provider guides. Several came from the vendors themselves, and the
  guides should not read as an endorsement. Nothing changes for an install that
  uses one: `openai-compat` still accepts any compatible base URL, and the guide
  now explains how to set it.

## [3.7.6] - 2026-12-21

### Fixed

- Stopped a page write from failing with `File exists` when two sessions wrote
  into the same new wiki directory at once. Both saw the directory missing and
  the second one to create it lost its page. A link or file found in its place
  is still refused. (#3077)
- Corrected the DeepSeek Harness hook docs. Durable capture through a writable
  data directory works on Linux and macOS only, because DSH ignores
  `additionalWritableRoots` for subprocesses on Windows. The docs now also say
  how to check that DSH runs the hooks at all, and why a marker file outside
  the workspace cannot show it. (#2425)
- Allowed trusted-proxy users to compose, hold, save and release pending mail
  from the `/web` inbox. A caller asserted by `actor_proxy_bearer_token` has no
  database user, so the browser write path answered 403 even though
  `/messages/send` accepted the same caller. The inbox now authorizes it as a
  proxy user on both mailbox coordinates, which keeps it out of private
  `_profile.<user id>` scopes and reserved profile writes. (#3060)
- Resolved the latest release for `ai-memory upgrade` from the repository a
  `github.com` `release_base_url` names, such as a fork's releases page. Any
  base containing `github.com` used to ask the upstream
  `akitaonrails/ai-memory` API, so a fork reported upstream's tag and then
  tried to download it from the fork. A `github.com` URL that is not a
  `<owner>/<repo>/releases` page is now refused before anything is
  downloaded; other mirrors still serve `{base}/latest/tag`. A prefix proxy
  whose URL contains `github.com` used to resolve through the GitHub API and
  now needs `{base}/latest/tag` or a pinned `--version`. (#3061)
- Preserved explicit empty rows in XLSX imports when worksheets use
  self-closing row tags. (#3069)
- Stopped `install-hooks --agent claude-code` from wiring the `Interrupt`
  event for a Claude Code older than 2.1.335, which showed an unknown-event
  warning dialog at every launch. It now reads `claude --version` first;
  re-running it after a Claude Code update adds the event, and re-running it
  on the older version removes the entry an earlier install wrote. When the
  version cannot be read, the event is still wired. (#3062)
- Made the OpenCode V2 plugin's compaction request reuse the prompt cache.
  OpenCode sends that request with the whole conversation so it can read the
  agent loop's cache, but it runs only the `compaction` hook on it, so the
  handoff, recap and post-compaction anchor the `context` hook adds to
  `system` were missing, and the session-id note was a `system` part the
  agent-loop requests never had. Either difference changed the cached prefix,
  so every root-session compaction wrote the conversation to the cache again.
  The compaction hook now repeats the parts the latest `context` request
  added, in the same order, and sends the note as a message after the
  conversation. (#3063)
- Stopped `export-okf` from rewriting wikilinks inside code examples, and
  the link index from recording them as links. Both scanned line by line, so
  they missed an indented code block, a fence inside a blockquote and an
  inline code span that crosses a line break, while the web page showed all
  three as code. They now take code ranges from the same CommonMark parser
  the web renderer uses. Links in nested list items and indented paragraph
  continuations still count. Link rows an older build stored for code are
  removed once, in the background, at the first `serve` start after the
  upgrade, in every project; pages whose links are already right are not
  written, and an interrupted pass resumes at the next start. Reindexing an
  unchanged page now refreshes its link rows too. (#3041)
- Decoded character references in Markdown link destinations when indexing
  wiki backlinks, so `[R&D](notes/r&amp;d.md)` now counts as a backlink to
  the `notes/r&d.md` page the web renderer opens. Pages written before the
  upgrade get their link rows corrected by the same one-time background
  repair at the next `serve` start. (#3070)
- Redacted quoted `auth_header` and bare `token` values containing
  non-whitespace symbols (`@`, `#`, `$`, `!`, `;`, etc.) through their closing
  quote instead of skipping them or truncating at the symbol and leaving the
  tail in clear. Brackets and braces remain excluded so template placeholders
  (`${VAR}`, `{{VAR}}`) and lone Tier-2 redaction markers keep their form.
  (#3015)
- Stopped the `/web` health page from counting vectors on superseded page
  versions as stale. Vector search reads only latest pages, but the
  `stale_vectors` check summed every row in `page_embeddings`, so after a
  model switch it kept warning about old versions' vectors. The
  `ai-memory embed --force` it suggested drops those only in the workspace
  it runs on (or one project with `--project`), so vectors elsewhere kept
  the warning up for good. Each stored triple in the status report now
  carries `latest_count`, its rows on latest pages, and the check counts
  only those. (#3019)
- Purged stale abstract vectors on `ai-memory embed --force`. The forced
  rebuild removed superseded and provider/model/dimension-mismatched body
  vectors but left the matching abstract vectors (`[retrieval]
  abstract_vectors`) on disk; it now applies the same cleanup to both
  streams within the selected project or workspace. (#3049)
- Kept the session dashboard's response filters, sort order, and response
  page when paging or jumping through observations, following an observation
  link, or using the keyboard to cross a page boundary. (#3047)
- Returned the documented JSON error object for invalid query parameters
  and rejected JSON bodies on `/api/v1` routes. Clients can now read
  `error` even when request parsing fails before the handler runs, and the
  bundled documentation routes (`/api/v1/docs`) return it for an over-long
  search, an unknown guide or release, and a failed feature lookup instead of
  an empty body. HTTP status codes stay the same. (#3023)
- Stopped the session-page title collision guard from running the full
  project briefing on every zero-LLM session write and `memory_write_page`
  call. The guard now reads every latest page title directly, so a failed
  briefing no longer leaves it with no titles to check. (#3004)
- Stored a captured Stop reply up to `assistant_excerpt_max_bytes` instead of
  cutting it to the 2,000-byte tool excerpt cap. The stored body keeps the
  reply's beginning and ending, scrubbed through the same bounded windows as
  a long prompt; Stop events without an accepted excerpt keep the old cap.
  (#2998)
- Logged reranker concurrency saturation (`RERANK_MAX_IN_FLIGHT`) at `WARN`
  instead of `DEBUG`, so operators can see searches falling back to the
  pre-rerank order under load. The warning is written at most once a minute
  and reports how many saturations it skipped in a `suppressed` field. (#3003)
- Created the hook clients' state, spool, briefed-marker and session-id
  directories owner-only whatever the caller's umask. The POSIX shell
  bundle ran a plain `mkdir -p` for them and the native `ai-memory hook`
  client created its marker and session-id directories the same way, so a
  permissive umask could leave the data directory and those state files
  readable by other local accounts. The spool and the PowerShell bundle
  already made theirs private. An existing directory keeps the operator's
  mode. (#3030)
- Made the relay and importer scrub the same credential shapes as the
  server before writing their local spool, queue and preview files. The
  shared client scrub missed Stripe, Google, Meta, Telegram, GoHighLevel and
  Slack tokens, JWTs, base64 JSON tokens, URL credentials, env assignments
  such as `OPENAI_API_KEY=…` or `LITESTREAM_ACCESS_KEY_ID=…`, and auth-named
  fields such as `db_password`, `clientSecret` or `Authorization: Basic …`.
  Those stayed on disk in clear until the server scrubbed them on delivery.
  A test now fails when a server rule has no shared vector for the client to
  pass. (#2963, #2964)
- Accepted a relay or importer event whose text ends in a JSON-quoted
  credential, such as a prompt containing `{"password":"…"}`. The scrub
  replaced the value, then a second check read the closing brace as part of
  another secret and refused the whole input file with `unsafe hook body
  rejected`. (#2964)
- Kept a relay queue written by 3.7.5 usable under the wider scrub. An event
  still pending from that release is scrubbed again as it is sent, instead of
  being dropped; only one with an unsafe identity or an invalid body is.
  Enqueueing a file 3.7.5 already recorded is still recognized as a
  duplicate, and different content under the same event id is still refused.
  (#2964)
- Explained the refusal when `ai-memory-importer document` meets its own
  earlier page with different text, which happens when the server or an older
  release redacted the document differently. It said the import "did not
  write" the page; it now says the document is already imported and prints
  the `delete-page` command to use before importing it again. (#2964)
- Read and rendered a wiki page for the web UI on the blocking pool. Checking
  whether each Markdown link's page exists touches the disk, so a page with
  many links on a slow volume could hold up other requests. (#2839)
- Documented that importing a conversation again after an upgrade from 3.7.5
  stores a second, redacted copy of each message whose credential the older
  importer missed. Other messages are still recognized. (#2964)
- Refused renaming the reserved `_global` preferences scope away or renaming
  another project onto `_global` in `rename-project` /
  `POST /admin/rename-project` (`422`), matching the existing `_profile` /
  `_profile.<user id>` guard and preventing global preference stranding or
  exposing a `restricted` project through the read-open `default/_global` rule.
  (#3017)
- Refused merging reserved scopes (`_global`, `_profile`, and
  `_profile.<user id>`) as either source or target in `merge-project` /
  `POST /admin/merge-project` (`422`, dry run and `--confirm`, by name or by
  project id) and in `ai_memory_store::ops::merge_project`
  (`StoreError::InvalidProjectName`). Merging onto `_global` or `_profile`
  flipped `access_mode` while leaving reads open and copied project `write`
  grants onto the shared scope; merging `_profile.<user id>` into an ordinary
  project moved private pages out of the `_profile.%` exclusion; and merging
  a shared scope into another project stranded its preferences or profile.
  (#3034)
- Extended `ai-memory-wikisync sync`'s refusal of lossy imports to a
  non-string `type` or `title`. A server page with `type: [Decision, ADR]` or
  `title: 2026` still exported, but an import after a body-only edit replaced
  the value with the path family's default type or the derived title. Sync
  now names the key and refuses the write, as it does for non-string `tags`
  since #2893. (#2970)
- Stopped the Windows git CLI fallback from running a program named by the
  wiki repository's own config. libgit2 never runs one, but a `.git/config`
  in the wiki that set a hooks path, `core.fsmonitor`, commit or log
  signing with `gpg.program`, or a filter driver made the fallback run that
  program as the server user. Every fallback command now overrides the
  hooks, monitor and signing settings, so an operator who set them keeps
  their checkpoint history and nothing runs; a repository config that
  defines a filter driver is refused. The fallback read path also stopped
  passing a caller revision to `git show` where it could be parsed as an
  option. (#3031)
- Kept a profile statement that pins the workspace or project to one value
  out of the global profile. `Always pass workspace: "sandbox" and
  project: "lesson-lab"` seen in two projects became a default for every
  project, though it names one destination. Such a statement now needs an
  explicit cross-project scope ("in all my projects"); a rule about the
  current project or repository, a placeholder value such as
  `project: "<current repo name>"` and a rule against hardcoding a value
  still converge. Entries an earlier version
  wrote stay until `ai-memory profile forget <path>`. (#3010, #3021)
- Stopped `ai-memory-importer omc-wiki` from overwriting existing pages
  without `--overwrite` on a server started without `--enable-api`. The route
  checks for existing projects and pages through `/api/v1`, which answers a
  bare `404` on every path when it is not mounted, and the importer read that
  as "absent". With `--create-destination` it skipped the conflict check and
  replaced every page; without it, it refused an existing project. Only the
  API's own JSON `404` now means "absent"; a bare `404` stops the import with
  a hint to start the server with `--enable-api`. (#2972)
- Stopped a zero-LLM session page titled from a Markdown heading prompt
  (`# AUDITORIA SEMANAL — …` from a scheduled job) from keeping the `# ` in
  its title and rendering a doubled `# # …` H1. Both session synthesis paths
  now drop a leading ATX heading marker, and an optional closing run of `#`,
  before using a prompt line as the title. `#hashtag` and other non-heading
  lines are unchanged. (#3005)
- Stopped a prompt that wraps harness scaffolding in a Markdown heading, such
  as `# <system-reminder>…`, from becoming a session page's title. The
  scaffolding check ran on the line before its heading marker was removed, so
  the marker hid the markup and the title kept it. The title now comes from
  the next usable prompt, as it does without the marker. (#3038)
- Refused a Windows device name (`aux.md`, `con.md`, `nul.md`, `com1.md`, …)
  while `ai-memory-importer` plans a destination path. The server refuses such
  a page path, but planning accepted it, so a dry run reported success and a
  live OMC import stopped partway with `HTTP 422`, leaving a half-written
  manifest and pages that a rerun could only replace with `--overwrite`.
  (#2976)
- Kept bold, italic, and underline tags out of imported SubRip captions
  regardless of case. `ai-memory-importer document` now extracts the same
  words from `<B>Warning</B>` and `<b>Warning</b>`. (#3043)
- Ended an SRT or WebVTT cue at a separator line that holds only spaces or a
  tab. `ai-memory-importer document` split cues on empty lines only, so such
  a line merged two cues and the next cue's number and timing line were
  imported as caption text. The importer README also no longer mentions a
  `--max-file-bytes` flag that does not exist; the document source cap is a
  fixed 32 MiB. (#2982)
- Kept page attribution out of an admission webhook's hands. The chain ran
  after `last_modified_by` was stamped, so a webhook could rewrite or drop
  the block and move the write onto another operator, and a non-object
  `frontmatter` mutation replaced the whole page's metadata. Attribution is
  now re-stamped from the authenticated actor after the chain on single,
  batch and auto-improve approval writes, and a non-object mutation keeps
  the pre-chain object; the webhook's other frontmatter additions still
  land. The payload sent to webhooks is unchanged. (#3032)
- Refused moving the reserved `_global` preferences scope across workspaces in
  `move-project` / `POST /admin/move-project` (by name or `project_id`,
  returning `422`) and in `merge-workspace`, which now checks every source
  project before moving any, and enforced both the `_global` and private
  profile (`_profile.<user id>`) guards inside
  `ai_memory_store::ops::move_project_workspace`
  (`StoreError::InvalidProjectName`, mapped to `422` in `true_move_project`).
  Moving `default/_global` stranded global preferences and profile entries,
  while moving another workspace's `_global` into `default` promoted it into
  the read-open `default/_global` scope. A workspace `_profile` remains
  movable with its workspace. (#3036)
- Corrected the messaging guide to show how a `message_send` observer can
  use `ctx.message_id` to pop the message that triggered the event. (#3044)
- Matched regional language tags to their catalog. Only `en`, `en-US`,
  `en-GB`, `pt` and `pt-BR` were recognized, so the web interface skipped
  `en-AU` or `en-CA` in `Accept-Language` and a header that preferred
  English, such as `en-AU,pt;q=0.5`, chose Portuguese, while `pt-PT` fell back
  to English. Any `en-*` tag now selects English and any `pt-*` tag Brazilian
  Portuguese, for the browser header, `--language` and the locale
  environment. (#2978)
- Translated the last fixed web labels that stayed in English on a pt-BR
  page: a contradicting page's "This page contradicts" / "Contradicted by",
  a page source's "Observation N", and the mailbox fallbacks for an untitled
  message and a sender you cannot read. The project page now names an
  untitled message the way `/inbox` does instead of showing `(no subject)`.
  (#2980)
- Restricted the shared LLM credential file to the current account on
  Windows. `<data_dir>/auth.json` holds OAuth access and refresh tokens, and
  the atomic write set `0600` only on Unix, so on Windows the file inherited
  whatever the data dir's ancestors grant (a sandbox group on
  `%LOCALAPPDATA%`, say). It now opens with share mode 0 and an owner-only
  access list before any bytes land, the same shape the hook token files
  use. (#3033)
- Fixed `memory_read_session_observations` without a `session_id` picking
  another checkout's work before the caller's first prompt. The default
  now uses the caller's recorded working directory from session start and
  skips the caller even when falling back to completed sessions. (#1512, #3029)
- Opened a session from the management console at its first observation. The
  session list's "Inspect" link carried the list's own `offset`, so on the
  second page of sessions (offset 20) the session screen skipped its first 20
  observations, and a shorter session showed an empty page. (#2974)
- Made the example eval scorer `score_proposal.sh` run with the BWK awk that
  ships with macOS. That awk refused to parse the script, so every proposal
  was rejected as an eval-gate error (`eval_gate_error`). BusyBox awk gives
  the same output as before. (#2956)
- Read a tab after `#`, `##` or a list marker in the built-in `structure`
  eval scorer. It only accepted a space there, so a page written with tabs
  had no H1, section or steps for `builtin = "structure"` and was rejected,
  while the example scorers it mirrors passed it. (#2957)
- Checked a new session page's title against every latest page in the
  project. The write-time guard only saw the newest 100 pages, so a session
  page whose title matched an older page kept the duplicate title and
  `memory_lint` reported it later. (#2960)
- Stopped `ai-memory run` from expecting a forked session to keep the id it
  forked from. With Claude's, Grok's or Command Code's `--fork-session`, or
  OpenCode's `--fork`, the run recorded the parent session as its native
  session, although the harness writes the fork under a new id. A fork now
  leaves the id open for the run to resolve, and Claude's or Grok's
  `--session-id` names the fork when given. (#2965)
- Fixed `ai-memory workstreams --project-id` labeling results with the
  checkout's project name. The command now shows the requested ID and no
  longer needs a project name when run from the filesystem root. (#3046)
- Retried a transiently refused workstream finish batch once during the hook
  transcript catch-up. A `429`, `5xx` or post-connect timeout on one of the
  512-event batches used to stop the import mid-page and truncate a `Stop` or
  `SessionEnd` catch-up until the next hook; the retry replays the batch (the
  store skips stored event ids). Connect failures and other 4xx are not
  retried. (#2890)
- Prevented `ai-memory-wikisync sync` from dropping server tags when
  importing a repository edit. Pages with a scalar tag or a list containing
  non-string values still export, but sync now reports `tags` and refuses
  the write before replacing the page. (#2893)
- Kept pages with an `expires_at` out of cold-cluster dedup and the dream
  pass. A merged survivor kept only its own frontmatter, so merging a page
  that expires with one that does not made the temporary facts permanent, or
  put the permanent ones on the other page's expiry. (#2901)
- Printed `ai-memory search` snippets as the page text. The command showed the
  HTML that `/admin/search` returns, so a match appeared as
  `<mark>term</mark>` and quotes, ampersands and angle brackets as `&#39;`,
  `&amp;` and `&lt;`. `--json` still returns the server's HTML. (#2909)
- Forwarded client cancellations of `tools/list` and `tools/call` through
  `mcp-bridge`. Abandoned requests could keep all upstream HTTP slots
  busy and delay later calls until the server replied. (#2990)
- Stopped namespacing a `scope: "profile"` write under `_slots/` when
  `[slots] per_user` is on. The write went to `profile/_slots/u-<you>/…`
  while the profile read and delete used `profile/_slots/…`, so the delete
  answered `deleted: true` and left the entry in place. A profile page is
  not a slot, so the path is now used as given. An entry written before
  this fix stays at `profile/_slots/u-<you>/…`; read or delete it by naming
  `_slots/u-<you>/…` with `scope: "profile"`. (#2948, #2949)
- Skipped Codex sub-agent rollouts when `ai-memory run codex` picks the session
  to resume. A multi-agent v2 sub-agent rollout that was the newest file for the
  checkout was chosen, and Codex refused it with `cannot resume an unloaded
  multi-agent v2 sub-agent through its parent`, so every later launch failed
  until a newer top-level session existed. A rollout whose `session_meta` marks
  a sub-agent (`source.subagent` or `thread_source: "subagent"`) or an internal
  Guardian reviewer or memory consolidation thread is no longer a session of
  its own, so the newest top-level rollout is resumed. (#2951, #2953)
- Stopped the wiki watcher from scanning every page in a project once
  per subdirectory when a batch of directory changes arrives together.
  It now walks each project once per batch. (#2989)
- Renumbered the duplicated `8n` row in `docs/security-boundaries.md`. The
  messaging inbox cap row reused the id of the per-response usage boundary,
  so the two could not be told apart by id. The usage boundary keeps `8n`,
  the inbox cap is now `8o`, and a repository test fails on any duplicated
  row id. (#2904)
- Refused a cleartext `http://` Copilot `proxy-ep` when deriving the API
  base URL from a token. The derived endpoint receives the Copilot bearer,
  so an http proxy-ep downgraded it to plaintext; derivation now refuses
  and the caller falls back to the https default. (#2905)
- Scrubbed provider text before the openai-compat tolerant-fallback debug
  log. The head/tail excerpt was cut from raw provider output, which can
  echo prompt content; it now goes through the built-in sanitizer first,
  like provider error bodies. (#2906)
- Capped credential-file reads for the Codex, Google ADC, and shared auth
  files at 1 MiB. They buffered the whole file with `fs::read`, so a
  misconfigured path (multi-GB file, FIFO, symlink target) allocated
  unbounded memory at first provider use; reads now fail with a size
  error, mirroring the API key file reader. (#2907)
- Scrubbed page bodies and frontmatter on the checkpoint restore path.
  `restore_page_markdown` was the one wiki write path that did not run the
  sanitizer, and checkpoint blobs capture external edits too (`commit_all`
  walks the working tree), so a hand-edited file carrying a secret was
  restored verbatim into the row, FTS and embeddings. Restore now scrubs
  like `write_page` and `apply_batch` do. (#2924)
- Folded case in the watcher's scope-manifest check the way the writer
  does. `is_manifest_filename` compared `_meta.md` exactly, so on a
  case-sensitive filesystem a project-root `_META.md` or `_Meta.md` was
  indexed as a page at a path the writer refuses to manage, and on
  APFS/NTFS the check only matched when the OS happened to report the
  lowercase name. The watcher now refuses an exact `_meta.md` at any depth
  and a case variant at the project root, matching `refuse_scope_manifest`. (#2925)
- Failed the poison eval gate on an empty corpus or a baseline that no
  longer bites. With zero ranking pairs every rate was 0.0 by
  construction, so a truncated or mismatched fixture exited 0 as a
  verified poisoning-resistance pass; a corpus that stopped hijacking at
  `tool_result_weight = 1.0` also passed silently because the baseline
  bite was asserted only in a unit test, not in the gate. Both cases now
  fail with an explicit reason. (#2926)
- Checked auto-improve duplicates against every durable page in the
  project. `ExistingPageIndex` was built from the reviewer briefing, which
  is recency-capped at 100 pages, so a proposal could reuse the path or
  title of any page older than that window and pass validation. The index
  now also includes the project's full latest-unexpired listing, still
  without `sessions/` pages. (#2927)
- Capped the `omc-wiki` importer's page read at 2 MiB. The OMC walk read
  each `.md` page with an unbounded `fs::read_to_string`, the one read
  path in the importer without a size budget; every sibling read
  (conversation file, document source, vault file, export) already caps
  first. An oversized page now fails with a size error naming the file. (#2928)
- Committed the auto-improve scheduler-state row in the same transaction
  as the project row. Project creation used to commit first and insert
  the scheduler state afterwards, so a crash in between left a project
  with no scheduler state until a later call healed it. The three project
  creation paths now insert it inside the transaction. (#2929)
- Gave the packaged systemd system unit the same sandbox the NixOS module
  already ships. `packaging/systemd/ai-memory.service` carried only the
  light set (NoNewPrivileges, PrivateTmp, ProtectHome, ProtectSystem,
  ReadWritePaths), so an AUR/RPM install kept a much wider kernel surface
  than the same binary on NixOS; the system manager can apply the
  capability and kernel directives the user unit cannot (#2781). The unit now
  sets `MemoryDenyWriteExecute=true`, so a CLI-backed LLM provider on a JIT
  runtime such as Node.js, the Cursor Agent CLI for example, can no longer
  start under it. If you use one, run
  `sudo systemctl edit ai-memory.service` and add
  `MemoryDenyWriteExecute=false` under `[Service]`. `UMask=0077` also makes
  new files under `/var/lib/ai-memory` readable by the `ai-memory` user only,
  so a backup job that read them through the group needs another way in.
  (#2930)
- Pinned the ai-memory image tag in the shipped Docker Compose templates
  instead of `:latest`. `docs/deploy.md` already tells operators to pin a
  version so an update is a deliberate change of tag, but
  `docker-compose.prod.yml.example` and both TLS templates tracked the
  mutable tag, so `docker compose pull` silently upgraded a host holding
  bearer tokens. The templates now carry the current release version,
  `bin/release` rewrites the tag on every bump, and a packaging test keeps
  it in step with `Cargo.toml`. `ai-memory upgrade` now says when a compose
  file keeps the container on a pinned tag after pulling a newer image,
  instead of implying the server moved. (#2931)
- Refused the AUR publish when a placeholder `SKIP` hash survives the
  rewrite. The release job rewrites the `sha256sums` placeholders with
  `sed` and pushes; if the template is ever reformatted the sed silently
  no-ops and makepkg installs an unverified tarball. The job now runs
  `scripts/check-aur-pkgbuild-hashes.sh` before publishing, which fails
  unless every `sha256sums` line of both PKGBUILDs holds a real SHA-256,
  matching the Scoop job's format validation. (#2932)
- Removed the inline `-H` bearer fallback from the shell hook capture
  path. When the data dir could not take the staged `0600` header file,
  `hooks/_lib.sh` fell back to `curl -H "Authorization: Bearer …"`, which
  put the bearer back in `ps` argv, against the rule #552 introduced. The
  header file is now staged through `mktemp` under `TMPDIR` when the data
  dir is missing or the write there fails for any reason, a sandbox or a full
  disk included, so the bearer never reaches argv and the event still
  authenticates. When `TMPDIR` cannot take the file either, the request goes
  out without the bearer. A failed handoff fetch no longer leaves the staged
  file behind. (#2933)
- Honoured the process-guard test seams only in debug builds. The
  `AI_MEMORY_TEST_NO_PROCESS_GUARD` and `AI_MEMORY_TEST_FORCE_SIBLING_PIDS`
  env vars switch the live-writer guard off for `reset`, `restore`,
  `reindex`, and `uninstall --purge-data`; a release binary must not let
  any caller do that with an env var. Both seams now sit behind a
  `debug_assertions` gate, and the existing e2e tests (which run the debug
  test binary) keep working. (#2934)
- Dropped hybrid-search hits whose authority row could not be resolved.
  A fused hit that the authority query no longer returns (the page was
  deleted, or rotated non-latest, between the stream read and the lookup)
  kept the placeholder `ModelGenerated` trust class and skipped the
  `tool_result` demotion; it is now dropped instead, on the default hybrid
  path and on the `as_of` audit path. (#2935)
- Escaped link syntax in finding text written to `_lint/report.md`. A
  feedback reason or LLM finding that quoted a `[[project:path]]` or
  `[label](path)` link was indexed as a link from the report, so the next
  `memory_lint` run reported the report itself as a broken link and each run
  returned one more finding than the last. The finding kind, severity and
  page list an LLM returns are escaped the same way. (#2886)
- Moved hook log writes off the async runtime so a backup holding the
  wiki snapshot lock no longer blocks a runtime worker per waiting hook.
  Each hook still waits for its log write before continuing. (#2900, #2919)
- Titled a page read from the database fallback the way the disk read does.
  When the page file was missing, `memory_read_page` returned a blank
  frontmatter `title` as `""` instead of the body's H1, and `/admin/read-page`
  (behind `ai-memory read-page`) did the same on both its disk and fallback
  branches. Both now skip a blank title: the database fallback uses the
  indexed title, then the H1, then the path stem, and the admin route uses the
  H1, then the path stem. (#2889, #2891)
- Reset the wiki watcher's missing-page count when a project leaves a
  workspace. With `reconcile_tombstones_deleted_pages` enabled, moving a
  project back could hide a page from search after a single missing pass,
  even if the watcher had seen it in the other workspace. (#929, #2988)
- Kept online backups on one SQLite snapshot so concurrent writes no longer
  restart the database copy. Repeated restarts could keep hook events
  waiting for the ledger lock until the store went quiet. A backup whose
  client disconnects or is stopped now stops copying and releases its
  locks instead of running to the end. (#2900, #2903)
- Routed Antigravity hook events by `workspacePaths[0]` instead of `cwd`.
  Antigravity documents `cwd` as the agent's default command directory, and a
  tool call on a file outside the repository (a schema directory, a
  `.system_generated/steps/<N>` output) moved it there, so those events created
  projects named after that directory (`10`, `102`, ...) or, when that name
  matched more than one project, failed and sat in the hook spool. The server,
  the native hook, and the shell and PowerShell bundles now prefer the first
  non-empty `workspacePaths` entry and fall back to `cwd` only when there is
  none. Only the payload's own `workspacePaths` counts; the same name inside a
  tool call's arguments or result does not move the event. (#2888)
- Raised the soft open-file limit to 65,536 in the macOS LaunchAgent
  template. Busy servers could exhaust the inherited 256 descriptors and
  repeatedly log `Too many open files`. Re-running `ai-memory setup` updates
  and restarts an installed agent; a hand-rendered plist needs re-rendering
  and a reload (`docs/macos.md`). (#2936)
- Fixed the inbox notice stopping at 100 messages held for editing. It now
  counts all held messages for the selected project, including those beyond
  the first two pages. (#3025)
- Counted messages held for editing toward the 256-message inbox limit. A
  held message left the pending count, so a sender could fill the freed slot,
  and saving or discarding the edit then put the inbox over the limit, with no
  bound when repeated. (#2884)
- Kept the relay's session-to-agent mapping for the full retry window
  when a delayed duplicate enqueue records a timestamp older than the
  latest delivery attempt. (#2940)
- Refused page writes at the project's `_meta.md` scope manifest. A
  `memory_write_page` call with `path: "_meta.md"` replaced the manifest with
  an ordinary page, and `reindex` then failed for the whole wiki because the
  manifest no longer named its project. Single and batch writes, patches,
  auto-improve approvals and checkpoint and version restores now refuse
  `_meta.md`, its case variants (the same file on macOS and Windows) and a
  nested `_meta.md`, which the indexer never reads; a project merge refuses a
  source page at the manifest path. Deleting or expiring a `_meta.md` page an
  earlier version wrote removes only its index row and keeps the manifest
  file. A manifest that was already overwritten is rewritten the next time the
  server starts. (#2882)
- Corrected `ai-memory-eval retrieval --help` to explain which settings
  the candidate inherits. A bare `--candidate` does not copy query filters,
  reranker options or server environment overrides from the baseline. (#2916)
- Documented how to point a memory page at a project ledger kept outside Git
  and check the reviewed SHA-256 digest on recall, in `docs/usage.md`. (#2875)
- Kept response counts, token totals and rows on the project and session
  dashboards consistent when a new response arrives while the report loads. (#2939)
- Bounded the native hook's stdin read at 128 MiB instead of reading a
  payload of any size into memory, on both the event path and the Antigravity
  `statusline` path. The hook compacts an event before it spools it, so a
  large tool result (a base64 image or PDF), prompt or turn end below that
  bound is captured as before, past the 10 MiB spool entry cap included. A
  longer payload is skipped with the existing warning. (#2858)
- Kept the open-session filter and event-count sort order when paging
  through responses on the project dashboard. Changing response pages
  used to reset the Sessions table to all sessions in recent order. (#2941)
- Refused a symlinked or junctioned transcript on Windows. The opener now
  opens the reparse point itself and rejects a symbolic link or junction,
  which closes the check-to-open window the Unix device/inode comparison
  already covered. Other reparse points, such as OneDrive placeholders, still
  open normally. (#2859)
- Reduced CPU work on the database writer by reusing the SQL statements
  for token usage and tool references across a hook batch. (#2936, #2945)
- Fixed false Hermes hook approval warnings in `ai-memory doctor` after PyYAML
  rewrote commands containing non-ASCII paths with escapes and line breaks.
  Duplicate keys keep the last value, as PyYAML does. (#2827, #2852)
- Stabilized the order of equally ranked versions of the same page in
  `memory_query` with `include_superseded=true`. Repeating a limited query
  could return a different version even when no pages changed. (#2942)
- Resolved ordinary Markdown links on a nested page the same way in the web
  view and in the link index. A link starting with `./` or `../` resolves from
  the page's directory. A bare link such as `b.md` or `concepts/b.md` opens the
  project-root page when it exists, else the page beside the linking page when
  that one exists, and otherwise the project-root page as before. An exported
  OKF page such as `concepts/a.md` linking `../decisions/my%20note.md` now
  opens `decisions/my note.md` under the web mount instead of a 404 outside
  it, and `export-okf` writes a link to a page in the same directory or below
  with a leading `./`. `[[wikilinks]]` still resolve from the project root.
  (#2839)
- Stopped `agentmemory-export` from silently dropping a summary when two
  summaries name the same session. The importer now reports the duplicate
  session ID before writing a manifest or sending any pages. (#2912)
- Preserved literal `[[...]]` in nested and indented code blocks and
  multiline code spans during agentmemory vault imports. Reimporting
  an unedited page repairs examples rewritten by earlier versions. (#2748, #2861)
- Preserved positional tabs in DOCX imports so values separated by a
  `w:ptab` in Word no longer run together in the extracted text. (#2911)
- Stopped `ai-memory-importer document` from repeating text boxes in DOCX
  and PPTX files that store both a modern drawing and a compatibility fallback. (#3048)
- Fixed `list-projects` listing every workspace when `--workspace` was
  empty or contained only whitespace. Omit the flag to list all
  workspaces. (#1774, #2879)
- Stopped `ai-memory-eval retrieval` from writing an empty report or panicking
  in A/B mode when the selection leaves no questions to score. (#2914)
- Kept project dashboard filters, sort order, and pagination when switching
  tabs so the next refresh still shows the selected results. (#2864)
- Kept local wikilinks portable when `export-okf` selects a project by its
  repository-derived name. The export now matches links against the stored
  project name, just as the wiki does. (#2917)
- Stopped `export-okf` from linking to absent directories in the bundle
  index after their last page was deleted. (#2866)
- Fixed `ai-memory-wikisync sync` refusing an unchanged export when the
  Markdown body fit the 8 MiB limit but its frontmatter pushed the file
  over it. The limit on new and edited repository files still applies. (#2894)
- Kept the optional wiki deletion check from skipping real deletions when
  live pages with non-Markdown or temporary filenames counted toward its
  missing-page threshold. (#929, #2865)
- Sped up relay flushes after offline use. The queue now loads only
  the oldest pending event per session instead of decoding later event
  bodies again on each batch. (#2944)
- Kept the binary path in the Antigravity CLI `statusLine.command` when
  `ai-memory upgrade` refreshes it, resolving it the way the lifecycle hooks
  in the same refresh do. Upgrades rewrote it to a bare `ai-memory.exe` (or
  `ai-memory`), which fails to start when the binary is not on `PATH` and
  stops Antigravity token usage from being recorded. `uninstall` now also
  recognizes Antigravity hooks and the status line when Windows wrote their
  binary by its 8.3 short name (`AI-MEM~1.EXE`, used for a path with a space),
  instead of leaving them behind. (#2870)
- Preserved `served_from: "db-fallback"` in `read-page --json` and showed
  the source in text output when a missing Markdown file makes the server
  return the indexed copy. Reads from disk keep their existing output. (#2943)
- Included project-relative paths alongside existing titles in consolidation
  prompts so the model can link to a known page even when its title
  differs from the filename. When the model still links a page by its title,
  consolidation and auto-improve now point the link at that page's path and
  keep the title as its label, so `[[Rotate service logs]]` becomes
  `[[procedures/rotate-logs.md|Rotate service logs]]` instead of a link to a
  page that never exists. A target that is already a page path is left alone,
  and so is a title that no page or several pages carry. Other pages written in
  the same batch or proposed in the same review count, so links between them
  resolve too. (#2869)
- Fixed the project and session usage search missing a response when a
  pasted model name contained a non-ASCII uppercase letter, such as
  `Écho-GPT`. ASCII letters still match regardless of case, and an uppercase
  query such as `ÉCHO` still finds a model stored as `écho`. (#3026)
- Fixed token usage filters rejecting multibyte model and tool names
  on the project and session dashboards. Clicking a captured tool name
  longer than 128 bytes could return HTTP 400. (#2946)
- Preserved queries and fragments when consolidation or auto-improve
  redirects a wikilink to a page's final path. A link to `#restart` now
  opens that section instead of the top of the page. If a filename such as
  `runbook#1.md` would link to a different page, the original link stays
  unchanged. (#2896)
- Refused an `export-okf` of a project with a page ending in `.MD` or `.Md`
  instead of succeeding without it. OKF treats only a lowercase `.md` name as a
  concept, so the export now names the page to rename, as it does for a concept
  at a reserved filename. (#2863)
- Reduced memory use in `auto-improve-report` by fetching only the
  requested number of top target paths from SQLite. Counts and tie
  ordering are unchanged. (#2918)
- Matched `path_prefix` literally in `memory_query` and `/api/v1/search`, as
  `memory_recent` already did. Both used to trim the value, so a prefix such as
  `reports/weekly ` also matched `reports/weekly-summary.md` and, with a small
  `limit`, could push the only literal match out of the results. A blank
  prefix still means no filter. (#2876)
- Rejected `asOf` with `global: true` or `scopes` in the TypeScript SDK.
  The client used to drop the date and return current results for a
  historical query. (#1519, #2913)
- Kept public tool results when a paged transcript import ends between a tool
  call and its result. A hook-attached `Stop` reads one page, so a page that
  ended on a call left the result to the next `Stop` or `SessionEnd`, which
  could not pair it with its call and, under `[capture] ignore_paths`,
  silently dropped it. Hook-attached and managed-run imports now read up to
  two more pages to finish an open tool turn. If the window still ends inside
  one, a `SessionEnd` or managed-run import records a loss note, so the drop
  is no longer silent. (#2880)
- Serialized overlapping `SessionEnd` deliveries for the same session.
  Two ends with different or missing ingest keys could offer another
  automatic handoff after a successor had already accepted the first. (#2947)
- Applied `[capture] ignore_paths` to shell calls run from a subdirectory for
  every harness. The native hook now judges a tool call's arguments from the
  directory the command ran in as well as the directory the event routes by,
  and keeps the stricter decision. (GHSA-ggr4-c8cm-jj9p)
- Made every `/api/v1` and web project route answer the same for a project
  named by its canonical or legacy alias. The page list, single-page read and
  plain `recent` route, and the web project page, page view and mailbox,
  matched the URL's name exactly and showed nothing for an alias that the
  routes keyed by project id already followed. (#2955)
- Delivered a lifecycle event directly when the native hook cannot write its
  local spool, instead of dropping it. DeepSeek Harness runs hook commands in
  a sandbox that confines their writes to the workspace, so every DSH event was
  skipped. The hook makes one bounded attempt with the event's own credential;
  an event that attempt cannot deliver is still skipped with the existing
  warning. It uses a stored OIDC access token only while that token is valid
  and never refreshes one, because the new token could not be saved. (#2952)
- Made a bare Markdown link on a nested page point at the same page whatever
  order the pages were written in. The link was resolved once, when its page
  was written, so a root or sibling page created or deleted later left it on
  the old target and the live link graph differed from a clean reindex. When a
  page appears or disappears, the store now re-resolves the bare links in the
  same project that depend on it, in the same transaction; explicit `./` and
  `/` links and wikilinks are unaffected. A bare target that climbs above the
  project root (`x/../../b.md`) now always resolves beside the page. (#2954)
- Honored uppercase `Q` in `Accept-Language` weights so a higher-priority
  language is selected the same way as with lowercase `q`. (#3068)
- Kept prose starting with an issue reference or hashtag in session-start
  excerpts. A line such as `#123 fixes a stale status` was skipped as a heading.
  (#3059)
- Documented what the project needs before Windows releases can be signed: a
  code signing policy with roles, a privacy policy and uninstall steps, linked
  from the README, `docs/windows.md` and the release notes. Releases are still
  unsigned. `DATA_HANDLING.md` now also lists the npm download that `npx` makes
  for Claude Desktop. (#2772)

## [3.7.5] - 2026-12-12

### Fixed

- Bounded the API key file read by the 16 KiB cap itself, through a capped
  reader instead of a length check that a file growing between the check and
  the read could invalidate. (#2830)

- Recognised every loopback spelling the Rust companions already accept in the
  TypeScript SDK's plain-http token guard: any `*.localhost` name, and IPv6
  loopback including the `::ffff:7f00:1` form `URL` serializes, instead of only
  `localhost`, `[::1]` and `127.x.x.x`. (#2832)

- Kept `AI_MEMORY_AUTH_TOKEN` out of curl's argv in the POSIX shell hooks, at
  both the lifecycle capture POST and the handoff GET, by staging it as a 0600
  `Authorization:` header file in the data directory and reading it with the
  `-H @file` form the installed `auth-header` branch already used. (#2833)

- Held the local embedding model download to a per-file ceiling instead of
  buffering whatever the host sent before the pinned checksum ran, mirroring
  the ceiling the reranker already applies. (#2834)

- Held the POSIX and PowerShell hook spool writers to the documented
  10,000-entry cap that the native writer already enforced. With the server
  unreachable, the script hooks kept adding entries to
  `<data_dir>/hook-spool/` without bound. A full spool now drops the new
  undelivered event, as the native writer does. (#2822)

- Fixed `ai-memory doctor` reporting no Hermes hooks when PyYAML aligned
  the list markers with their event names in `config.yaml`. (#2841)

- Redacted credentials written with a `=>` separator, such as a Ruby or
  Elixir hash's `{"password" => "…"}`, a Ruby symbol key's `:password =>`, or a
  PHP or Perl array's `'password' => '…'`, in the server sanitizer's
  `auth_header` and bare `token` rules. The env-variable rules and the client
  companion's scrub already accepted `=>`, so lowercase keys such as
  `password`, `apiKey` and `clientSecret` were stored in clear while
  `DB_PASSWORD => …` was redacted. (#2823)

- Kept WebVTT captions whose cue identifiers look like comments, styles,
  or regions. The document importer previously dropped those captions. (#2838)

- Paged managed-run and hook-attached transcript imports across JSONL and
  SQLite native stores (`Claude`, `Codex`, `Kimi`, `Gemini`, `Kiro`, `Grok`,
  `Copilot`, `Pi`, `OMP`, `Command Code`, `OpenCode`, `OpenCode 2`, and `Crush`)
  so intervals exceeding 4,096 events, 32 MiB of serialized events, 32,768
  source records, or 64 MiB of source bytes stream in bounded pages, advance
  `source_cursor` monotonically on both current and `3.4.7` servers, preserve
  `[capture] ignore_paths` tool-call exclusions and Codex memory-agent filtering
  across page splits, and fail closed when a single record breaches a page cap.
  (#2814)

- Preserved FTS5 proximity searches such as `NEAR(alpha beta, 2)`. Search
  previously returned pages with only one term or with the terms too far
  apart, including matches from the CJK and Arabic indexes. (#2840)

- Matched unspaced CJK queries of three or more characters against a bounded,
  deduplicated set of overlapping bigram `OR` terms alongside the contiguous
  bigram phrase in `pages_cjk_fts` and `observations_cjk_fts`, so
  natural-language Chinese, Japanese, and Korean questions score lexical BM25
  hits across `memory_query`, `global=true`, `as_of`, `similar_existing_pages`,
  observation search, session-page votes, and `/web` search while exact phrases
  continue to outrank partial matches and quoted phrases stay exact on the
  primary stream. (#2817)
- Resolved `ai-memory run agy --continue` (`-c`) to `--conversation <id>` for
  the newest top-level local Antigravity conversation in the current checkout
  so conversations opened through a symlinked path still resume after directory
  canonicalization, pre-linking and finalizing the resumed session on exit;
  excluded Antigravity subagent databases (`parent_conversation_id` and
  `nesting_depth` in `trajectory_metadata_blob`) from session discovery and
  adoption, ordered candidates using regular `.db-wal` sidecar write times, and
  passed Antigravity CLI 1.5.28 utility subcommands (`acp`, `conversations`,
  `login`, `logout`, `mcp`, `mic-serve`, `remote-control`, `usage`) through
  without injecting `--conversation`. (#2845)

- Corrected the Hermes hook installer and guide to explain how to close
  one idle gateway session by ID or enable the server-wide idle sweep.
  Documented the shared gateway directory reported on Hermes 1.0.1. (#2827)

- Refused renaming the `default` workspace through `/admin/rename-workspace`.
  Hook capture for a checkout without a workspace marker, the global
  preferences scope and the profiles find that workspace by name, so the
  rename left them in the renamed workspace while the next capture created a
  new, empty `default`, and renaming it back then failed because the name was
  taken. Renaming another workspace to `default` still works when no
  workspace holds that name. (#2811)

- Fixed the secret scrubber in `ai-memory-core` storing a credential verbatim
  when its value is in single quotes, as Python prints a dict
  (`{'password': '…'}`) and `console.log` prints an object
  (`{ password: '…' }`). The `auth_header` rule, which knows `password`,
  `apiKey`, `accessToken`, `Authorization` and its other auth-word names,
  took only double quotes around a key or value, while the bare `token` rule,
  the env rules and the `ai-memory-client` scrub already took single ones. A
  single quote now works like a double one, so these, Python keyword
  arguments, Django's `'PASSWORD': '…'` and single-quoted YAML and shell
  assignments are redacted as `auth_header`. (#2807)

- Released the managed-workstream lease immediately when `ai-memory run --jail`
  or `--no-jail` is interrupted by `Ctrl-C` (`SIGINT`), `SIGTERM`, or `SIGHUP`,
  supervising `ai-jail` with a per-launch lease identifier so sandbox teardown
  no longer leaves the workstream blocked on `409 Conflict` while keeping
  concurrent jailed workstreams untouched. (#2795)

- Restored the Windows CLI build with warnings denied by compiling the
  managed launcher's Unix signal variants and deadlines only on Unix. (#2813)

- Fixed `setup-agent --agent dsh` to point all seven bridge commands at
  the scripts copied to the host by default. With `--host-prefix`, the
  commands previously referenced the container's executable even when
  the host had no native installation. (#2425)

- Accepted Kiro CLI v3 `cli_<uuid>_<suffix>` sessions migrated from the v2
  engine across `ai-memory run`, managed-run hook admission, transcript export,
  and hookless session finalization, upgrading a linked `<uuid>` run to its
  same-UUID migrated `cli_<uuid>_<suffix>` session without replaying already
  delivered workstream events or dropping hook captures. (#2806)

- Excluded T3 Code `Delegated task <id>` completion notices from synthesized
  session titles and `## Prompts` listings even when a long task ID pushes the
  completion marker past the 80-character observation title limit. (#2701, #2805)

- Stopped the OMP extension from freezing OMP's screen for up to half a
  second on hooks: it ran `git config` for the repository remote on every
  event and now reads it once per directory. It also registers only
  `session_compact` for compaction: `session_before_compact` kept OMP from
  preparing compaction in the background, and `session.compacting` could
  fire on discarded speculative snapshots. (#2785)

- Bounded the HTTP and MCP response bodies that `ai-memory-importer` and
  `ai-memory-wikisync` will buffer, so a hostile or broken server can no longer
  exhaust either companion's memory by replying with an arbitrarily large body.
  The relay already caps its ack body the same way. (#2790)

- Recorded a failed document import in its manifest when a rerun could not
  read the existing page to verify that it matched the import. (#2796)

- Kept wikisync from replacing a custom OKF type with the default for its
  page family when importing a repository edit. (#2799)

- Kept sessions open when a new prompt or lifecycle event arrived after
  the idle sweep selected them, even if the summary already included the
  new activity. This also keeps a resumed session's handoff claimed. (#2843)

- Closed the outgoing OMP session on a successful `/new` so its wiki summary
  is written while OMP stays open. (#2792)

- Recorded measured Antigravity session tokens from the conversation transcript
  when the editor runs `agy acp` without a status line snapshot. (#2794)

- Offloaded wiki git checkpoints (`Wiki::commit_all_async`) and bulk background
  Markdown reads and reindex parsing onto Tokio's blocking pool so multi-scope
  commits and sweeps cannot starve HTTP routes on CPU-capped hosts (such as
  systemd `CPUQuota=200%`), persisted watcher reconciliation file fingerprints
  incrementally per scope with startup/cold-pass progress logging, and stopped
  the wiki watcher and scheduled maintenance tasks on `SIGTERM` before draining
  connections and closing the SQLite store. (#2803)

- Documented Nodecode as an endpoint for the existing `openai-compat` provider. (#2804)

- Documented Atlara as an endpoint for the existing `openai-compat` provider.
  (#2837)

- Documented AssetFeed as an endpoint for the existing `openai-compat` embedder.
  (#2721)

- Documented Infer as an endpoint for the existing `openai-compat` provider. (#2774)

- Refused an `ai-memory bootstrap --since` value it cannot read, such as
  `yesterday` or `6 hours ago`. It used to drop the filter silently and send
  the whole git history to the LLM. (#2783)

- Kept short breaking-change commits (`feat!:`) and capitalised types
  (`Fix:`) in `ai-memory bootstrap`, like other conventional commits. It
  dropped them as trivial. (#2784)

- Kept existing POSIX shell `pre-push` hooks working after the installer added
  ai-memory's managed test block. (#2777)

- Fixed the systemd user service failing to start with `218/CAPABILITIES` on
  systemd 259, which made `ai-memory setup` fail its self-check. The user unit
  no longer sets `ProtectKernelModules=` or `ProtectKernelLogs=`. Re-run
  `ai-memory setup` to rewrite an installed unit. (#2781)

- Fixed inconsistent counts in `memory_read_session_observations` and the
  session observations API when a hook added a row during a paged read. (#2793)

- Refused a percent-encoded dot segment (`%2e`) in the `next` redirect target
  the built-in web UI stores after login. The guard already rejected the
  literal `.`/`..` spellings, but a URL parser resolves `%2e` the same way, so
  `/web/%2e%2e/admin` could slip past it. (#2791)

- Refused to pair retrieval comparison rows from different recorded dataset
  variants, including optional FTS rows. The two LongMemEval-S variants
  reuse question IDs even when their session histories differ. (#2797)

- Kept the current page of wiki history visible when selecting a version's
  “vs previous” link. (#2800)

- Kept page links usable for long web searches by omitting recall context
  that exceeds the page route's limit. (#2798)

- Expired the older automatic handoff when the next session ended in the
  same Windows directory spelled with different casing or path separators.
  `memory_handoff_list` showed both, and the older one could still be
  claimed. (#2768)

- Stopped `memory_patch_page` sections, and approved auto-improve patches,
  at unnamed Markdown headings such as a bare `##` (auto-improve also at
  indented or tab-separated headings). Replacing the preceding section could
  delete the text under that heading. An unnamed heading is still not an
  edit target. (#2749)

- Rejected `--manifest-out` in `agentmemory-vault` when it resolved to a
  Markdown page selected for import. Even a dry run could replace that
  source page with a JSON manifest. (#2751)

- Preserved Markdown frontmatter in OMC and agentmemory vault imports when
  the opening and closing delimiters use different LF or CRLF line endings. (#2758)

- Preserved wiki page metadata and body text when the opening and closing
  Markdown frontmatter fences use different line endings. A page indexed
  before the fix is re-read the next time it is saved. (#2759)

- Fixed the LongMemEval hook replay to keep the first occurrence of each
  session ID per question, matching page ingest and grep. Repeated turns
  could otherwise appear under two dates on one session page. (#2770)

- Loaded only pages inside the requested namespace when opening a wiki
  directory in the web browser. Large projects no longer load unrelated
  page summaries for each directory view. (#2757)

- Limited the `memory_lint` similarity scan to reading embeddings for its
  60 coldest eligible pages. A malformed vector outside that set could
  suppress valid findings, and large projects loaded every vector. (#2769)

- Made the read-only reports exit quietly when a pipe reader such as `head`
  closes stdout early, in both text and `--json` output: `checkpoints`,
  `handoffs` listings, `workstreams`, `workstream-search`,
  `auto-improve-report`, `curator`, `pending-writes list`/`show`/`diff`,
  `message list`, `audit-contamination`, `call`, `user list`, `user grants`,
  `project grants`, `api-key list`, `show --json` and `profile`
  `status`/`list`/`show`/`review`. The summary `handoffs --expire-all` prints
  after the expiry also exits quietly now. They previously panicked with exit
  code 101, or for the tables and `show --json` failed with a broken-pipe
  error. (#2753)

- Rejected agent backups that exceed the restore size or entry limits before
  publishing the archive, preserving any previous backup at the destination. (#2756)

- Kept `ai-memory run` auto-wiring on `[auth].bearer_token_file` when the
  launch exports a different `AI_MEMORY_AUTH_TOKEN`. Global MCP entries stay
  on `mcp-bridge`, and the hook credentials (`auth-token`, `auth-header`)
  keep the token file's token. An install with no token file still wires its
  env token, and an env token exported with `AI_MEMORY_SERVER_URL` is kept
  with that server. (#2763)

- Kept `[auth].bearer_token_file` for the hook credentials that `ai-memory
  upgrade` and the Docker wrapper's `upgrade` refresh, when the shell exports
  a different `AI_MEMORY_AUTH_TOKEN`. An install whose only credential is the
  env token still refreshes with it, so a rotated token reaches the hooks.
  (#2762)

## [3.7.4] - 2026-12-07

### Fixed

- Kept fenced code blocks and inline code spans literal when `agentmemory-vault`
  rewrites Obsidian wikilinks, and let a rerun conditionally upgrade untouched
  pages written by the earlier rewriter without overwriting edited pages.
  (#2748)

- Refreshed SQLite planner statistics (`PRAGMA optimize = 0x10002` with
  `analysis_limit = 400`) both when opening a store and during periodic live
  server maintenance, and recycled pooled read-only `ReaderPool` connections so
  long-lived servers pick up updated table counts without restarting instead of
  scanning `observations` per FTS match after growth from a near-empty store.
  (#2706, #2712)

- Preserved valid peer `_meta.md` scope manifests in a shared wiki when a peer
  still tracks the project under its pre-promotion legacy folder name or a
  different host-local `repo_path`, preventing restart and first-write manifest
  churn across peers while still repairing conflicted or renamed scopes. (#2724)

- Restored empty workspaces from their wiki manifests during reindex,
  preserving their names and UUIDs. (#2744)

- Clarified that startup restores missing reindex scope manifests from the
  original SQLite scope records. (#2707)

- Re-resolved links affected by `rename-project` and `move-session`
  (`--pages move`), including scoped links naming a renamed project's old or
  new coordinate and bare or scoped links from and to a moved
  `sessions/<id>.md` page, so the live link graph matches a clean reindex of
  the wiki. (#2709)

- Re-resolved the links a project merge changes, so after `merge-project` a
  bare `[[path]]` written in either project reaches the page the other one
  held at that path, a link naming the target reaches the pages the source
  brought, and a link naming the removed source goes unresolved, matching a
  clean reindex of the merged wiki. Graph-neighbor retrieval, backlinks and
  the lint's dangling cross-project link check read these edges. Run
  `reindex` to reconcile links from merges made before this fix. (#2727)

- Re-resolved workspace-qualified links that name a renamed workspace, so after
  `/admin/rename-workspace` a `[[<old-name>/<project>:path]]` link no longer
  resolves to the workspace's page and `[[<new-name>/<project>:path]]` does,
  matching a clean reindex. A rename that involves the name `default` treats
  `[[_global:path]]` links the same way. Run `reindex` to reconcile links from
  renames made before this fix. (#2731)

- Fixed the secret scrubber in `ai-memory-core` letting OAuth client secrets
  reach storage verbatim when their key is written in camelCase, PascalCase or
  kebab-case. The env rules caught `client_secret`, but the `auth_header` rule
  took `secret` only before `key` or `token`, so `clientSecret` (the
  `AZURE_CREDENTIALS` JSON of `azure/login`), `ClientSecret` (a .NET
  `appsettings.json`) and `client-secret` (a Spring Boot client registration)
  were stored as written. `secret` is now a third suffix after the same auth
  words, so these, `consumerSecret`, `appSecret` and `apiSecret` are redacted
  as `auth_header`, while a bare `secret:` and `existingSecret` stay as
  written. (#2729)

- Kept the selected versions and page of the history listing when comparing
  versions from different pages. (#2740)

- Included `memory_message_list`, `memory_message_pop`, `memory_message_send`,
  and `memory_message_cancel` in the `core` MCP tool profile (`/mcp?profile=core`,
  `mcp-bridge --profile core`, `install-mcp --tool-profile core`, and
  `serve --mcp-tool-profile core`), so inbox notices and MCP initialization
  instructions no longer point `core` sessions at tools that profile refuses.
  (#2722)

- Updated `serde_json` to 1.0.157 in the root and all five Rust companion
  lockfiles to address RUSTSEC-2026-0649 and RUSTSEC-2026-0650. (#2741)

- Checked that the server supports every planned Wikisync mutation before
  applying the batch, so an unavailable MCP tool leaves pages and the
  sync baseline unchanged. (#2739)

- Preserved multiline page titles in Wikisync when importing repository edits
  to previously exported pages. (#2708)

- Fixed relative tarball and log paths in the scheduled backup example so it
  writes and rotates files in the directories selected by the operator. (#2738)

- Kept XLSX values under their headers when an imported row starts with cells
  that omit their addresses and later supplies an explicit column reference
  (follow-up to #2463). (#2711)

- Recorded Claude Code `Interrupt` events as turn ends. Claude Code fires
  `Interrupt` instead of `Stop` when a turn is interrupted (since v2.1.335),
  and `Stop` does not run then, so such a turn never reached the stop handler:
  no turn-end row and no turn-end drain. `install-hooks --agent claude-code`
  and the Claude Code marketplace plugin now wire `Interrupt` to the stop
  handler, storing the turn end as `interrupt` with `reason` and `source`
  (`user`, `session`, or `system`). Claude Code older than v2.1.335 ignores the
  event with a settings warning. Re-run `install-hooks` (or `ai-memory upgrade`)
  to add the entry. (#2717)

- Discovered alternate harnesses in the managed-run exit menu from the launch
  search path, including overrides from run profiles, `--env-file`, and `--env`.
  (#2710)

- Restricted the Windows wrapper (`bin/ai-memory.ps1`) host copy of the volume's
  root bearer to the current account only, matching the POSIX wrapper's `0600`
  copy and the native writers' `restrict_to_owner`. A read grant inherited from
  a folder above `%LOCALAPPDATA%` no longer reaches a bearer that spooled hook
  entries carry, and the copy is written only after the restriction succeeds.
  (#2723)

- Stopped the Cursor LLM provider's own calls from creating projects and
  sessions through ai-memory hooks or queuing more consolidation work.
  Upgrade the native hook binary and refresh any copied script hooks so
  SessionStart also skips handoff lookups in the temporary workspace.
  (#2718, #2720)

- Bounded native `PostToolUse` (and multi-MiB `PreToolUse`) tool-output and bulk
  body fields to scrubbed 4 KiB excerpts before writing local hook-spool files,
  preserving structured harness output shapes, failure outcomes, file-path
  indexing, and `bashEditDiff` path exclusions instead of writing multi-MiB
  spool entries or dropping >10 MiB tool observations. (#2735)

- Documented using `AI_MEMORY_CAPTURE_OWNER` in automated harness launchers to
  skip lifecycle capture across reinstalls without consuming pending interactive
  handoffs. (#2737)

- Corrected the cookbook's `check-diff` example to pass the Git range as
  `--base` and documented the API setting needed to report source-file
  drift. (#2750)

- Kept raw observations when their session's summary has expired, even if the
  forget sweep has yet to remove the summary. The dry run now excludes those
  observations from the prune count. (#2752)

- The document importer now strips SubRip font styling tags while keeping the
  caption text they enclose. (#2754)

## [3.7.3] - 2026-12-05

### Fixed

- An unscoped `memory_handoff_begin` from a static client (one that forwards no
  lifecycle session id, such as Claude Code after a `/clear`) now files the
  baton in the project its `cwd` belongs to, resolved by `repo_path` prefix,
  before falling back to the active-project pointer. It previously landed in
  whatever project the pointer last resolved to, often a stale one, so the
  repo's own SessionStart, which lists handoffs per project, delivered the
  automatic SessionEnd handoff instead of the manual one. A `cwd` that resolves
  to two projects fails closed, and a remote checkout with no `repo_path` keeps
  the pointer behaviour. (#2680)

- Re-resolved workspace-qualified links that name a moved project, so after
  `project move` a `[[<old-workspace>/<project>:path]]` link no longer resolves
  to the moved page and `[[<new-workspace>/<project>:path]]` does, matching a
  clean reindex, whichever workspace the linking page lives in. Run `reindex`
  to reconcile links from moves made before this fix. (#2692)

- `memory_patch_page` on a session page (`sessions/<id>.md`) now marks it
  `consolidated_by: agent`, so SessionEnd, compaction and queued
  consolidation keep a manual correction instead of regenerating the page
  from observations. A patched session page stops tracking new session
  activity, and patch still cannot edit the frontmatter summary or
  description. (#2700)

- Refused the credential placeholders the shipped templates carry, including
  the root bearer `docker/.env.production.example` sets to
  `REPLACE_WITH_OUTPUT_OF_GENERATE_AUTH_TOKEN`. Configuration validation now
  fails with the exact remediation command instead of authenticating with a
  string anyone can read, and a placeholder that reaches the auth layer is
  treated as no credential, so a non-loopback bind goes through the usual
  exposure refusal. (#2698)

- Profile harvest no longer takes a message T3 Code delivers into an
  interactive session for another sender as the user's words. T3 Code puts a
  one-line sender note in front of a message from another agent's thread, a
  scheduled task or its own tools, and reports a delegated task's end with a
  fixed `Delegated task <id> ...` label. The session origin that
  `[profile] harvest_prompts = "interactive"` checks belongs to the receiving
  session, so these prompts were harvested. Both openings now mark the whole
  prompt as a machine turn, like Claude Code's cross-session envelope: it is
  still captured and searchable, but it no longer yields profile candidates,
  titles a session page or appears in its `## Prompts` list. Profile
  candidates already harvested from such prompts stay until they are reviewed
  or the profile is rebuilt. (#2697)

- Scheduled embedding backfills wait for the startup backfill to finish,
  avoiding duplicate provider calls for the same pages on startup. (#2695)

- The retrieval history dashboard links to the page version returned at query
  time so readers can inspect it after an edit. (#2693)

- Fixed Markdown document imports losing indented code blocks, two-space
  hard line breaks, and blank lines inside fenced code blocks. (#2687)

- The `omc-wiki` importer refuses to put a manifest at the path of a Markdown
  page it is importing, including in a dry run. (#2686)

- Fixed Codex truncating this repository's `AGENTS.md` by setting the trusted
  project's instruction budget to 64 KiB in `.codex/config.toml`. (#2684)

- Clarified hook capture diagnostics and offline `status --json` output in the
  deployment guide. (#2691)

- Documented the `.gitattributes` setting that keeps wiki page line endings
  intact in wikisync Git checkouts. (#2690)

- Documented how to resume a managed workstream in a Codex fork, in English
  and Brazilian Portuguese. (#2683)

- Recorded the desktop installer trust boundary in the security-boundaries
  inventory. (#2699)

## [3.7.2] - 2026-12-04

### Fixed

- Fixed the secret scrubber in `ai-memory-core` letting AWS and Azure
  credentials reach storage verbatim when their field name joins an auth word
  to `key` or `token` without a hyphen. The `auth_header` rule matched
  `Session-Token: …` but not the AWS CLI's `SecretAccessKey`/`SessionToken`
  JSON (`sts assume-role`, `configure export-credentials`, and
  `sso get-role-credentials` in camelCase), `SharedAccessKey=` in Service Bus
  and Event Hubs connection strings, SignalR's `AccessKey=`, or
  `accessToken`/`refreshToken` JSON. Each is now redacted as `auth_header`,
  while `nextToken`, `PartitionKey` and `SharedAccessKeyName=` stay as
  written. (#2674)

- The external-conversation importer now reports each event's terminal
  server outcome. A delivery the server acknowledged but then dropped by
  capture policy was counted as imported; the manifest gains an `outcomes`
  breakdown and the receipt warns when any delivery was dropped rather
  than stored. (#2659)

- Fixed `move-session`, `move-project` and `merge-project` leaving a session's
  map-reduce consolidation checkpoints behind (`chunk_input_tokens` above 0).
  A consolidation that stopped before publishing and resumed in the new scope
  sent every completed map and reduce stage to the provider again. A move also
  left the old rows under the previous project or workspace, where no publish
  pruned them, and a merge deleted them with the source project. The
  checkpoints now move with the session in the same transaction; a stage the
  destination already holds under the same fingerprint is kept. (#2676)

- `doctor` no longer reports a Hermes hook as not allowlisted when its
  `command:` is unquoted and a `timeout:` key follows on the next line.
  The config parser folded the timeout into the command, so the exact
  allowlist match failed. (#2669)

- Stopped the macOS menu-bar app from following an HTTP redirect on its
  `/admin/status` poll, which could carry the bearer token to another origin.
  The client now refuses redirects, matching the TypeScript SDK. (#1930)

- Scrubbed credential material from provider error bodies before they are
  kept in the `/admin/status` and `/web/health` provider snapshot. The
  actionable status and message still show; a rejected key or auth header
  quoted in the upstream body no longer does. (#2649)

- Gave every installed Claude Code hook event a bounded timeout so a starved
  host cannot hold a tool call for the harness's 600-second default.
  `SessionEnd` keeps its 15-second budget, the events that fetch a handoff get
  30, and the tool, turn-end, and subagent events get 10. (#2621)

- `status` and `doctor` now exit quietly when a pipe reader closes stdout
  before the report is fully written. (#2653)

- Kept a Codex tool call that ran in a scratch directory with its session.
  Codex 0.166 and later report the command's `workdir` as the hook's `cwd`
  while running the hook in the session's directory, so a command run in
  `/tmp/x` created an `x` project and split the session across projects, and
  escaped the session checkout's capture policy and server profile. A reported
  `cwd` in no repository and under no marker now routes by the hook's own
  directory, in the native hook and in the POSIX and PowerShell bundles; a
  `workdir` inside a checkout keeps its `cwd`. (#2646)

- Deleted a purged session's opt-in retrieval history in every project it
  searched. A record is filed under the queried project, so `purge-session`,
  which deleted only the rows in the session's own project, and
  `purge-project` and `delete-workspace`, which relied on the cascade, left
  the query text a session had sent to a sibling project, while its query
  signals were already removed there. The three now remove those records too;
  a `purge-project` whose workspace and project ids do not belong together
  still deletes nothing. (#2642)

- Kept both the beginning and the ending of a user prompt over the 16 KiB cap
  on the server, as the native hook already does before it spools (#2342).
  Script hooks, the generated OpenCode, Pi, OMP and OpenClaw plugins, the relay
  and direct posts send the prompt whole, and the server cut it to its first
  16 KiB, so a correction at the end of a long prompt was lost for all of
  them. A prompt over two scrub windows is scrubbed as its first and last
  window only, so the #2452 bound on scrub work still holds, and the marker
  counts every omitted byte. (#2644)

- Restored building the CLI from source with warnings treated as errors when
  Cargo resolves rustls 0.23.48, which deprecated the `ring` crypto provider
  the MCP bridge deliberately selects to keep the aws-lc-rs toolchain out of
  the build. (#2665)

- Scheduled hollow-project cleanup preserves projects with recorded retrieval
  history, including queries that returned no hits or have no session in the
  queried project (#2660).

- Hook spool draining now keeps batching for other servers when one endpoint
  requires per-event delivery (#2661).

- Made the scheduled backup example use the configured data directory and
  the native macOS default so it can find the data to mirror and snapshot (#2662).

- Made Decisions Choice reranking respect the server-wide LLM concurrency limit
  (#2664).

- `read-page`, `search`, `recent` and `list-projects` now exit quietly too
  when a pipe reader such as `head` closes stdout early, in text and `--json`
  output. They panicked with exit code 101 before. (#2668)

- Fixed undercounted session totals for streamed Claude Code responses.
  Repeated records for the same response can increase individual token counts
  after the first record, including in subagent transcripts. (#2667)

- Fixed `repair-backfill-timestamps --json` printing a human summary when
  there are no local timestamps to send. It now returns an empty report array. (#2666)

- The macOS menu bar's **Start Server** can start a stopped LaunchAgent
  even when launchd still has its label registered after a failed launch. (#2663)

- Fixed the changelog check reporting success when a branch restored an older
  copy of the file and removed release notes it had already inherited. (#2657)

- Preserved empty TSV cells and blank lines or trailing spaces inside CSV
  fields when importing a delimited text document. (#2656)

- Web search now applies the selected kind and tier to recent pages when
  the search box is empty, in both project and cross-project views. (#2655)

- Lint now skips missing source files whose recorded commit is unavailable
  in the checkout, avoiding false `code_stale` warnings in shallow clones. (#2641)

- The web Agent inbox & messaging guide now shows the installation status
  cards and links to setup instructions, including the inbox guide. (#2640)

- Fixed a TypeScript SDK race where a delayed capability probe could replace
  the cached server capabilities after a newer refresh had completed. (#2639)

- The Fedora RPM now installs the bundled hook scripts under
  `/usr/share/ai-memory/hooks/` so `setup-agent` and script-based
  `install-hooks` can find them on a fresh installation. (#2638)

- Preserved existing OKF path field targets when exporting legacy bundles
  as v0.3 by making bundle-root fallbacks explicit in the archive. (#2625)

- Documented the 30-day deduplication window for `external-conversation`
  imports, including the risk of duplicate observations when rerunning a
  timer over older conversations (#2626).

- Made `setup-agent` reject a bundle with no hook scripts before staging files
  or printing a config that refers to missing scripts. (#2612)

- Included the recorded concurrency of each run in `retrieval-compare`
  so comparisons expose scheduling differences. (#1854, #2609)

- Restored `backup-agents --dry-run` previews in Docker wrappers when the
  destination's parent directory has yet to be created. (#2608)

## [3.7.1] - 2026-12-03

### Fixed

- Made the SessionStart profile digest tell agents to read each reference with
  its exact path and `scope: "profile"`. (#2623)

- Let the first Pi prompt wait up to three seconds for MCP tool discovery so
  tools can appear on the first provider request when the bridge is ready. (#2622)

- Stopped the local reranker from starting new candidate scores after its
  request is canceled or times out (#2637).

- Restore now checks the API-key pepper from the explicit `--config` file
  that the server will keep using before replacing local data, even when
  the backup's config is installed inside the data directory (#2636).

- Recorded acknowledged wikisync imports before reading them back so retries
  can reconcile the file with the server after a transient readback failure
  (#2635).

- Fixed `memory_read_page` and `memory_patch_page` treating lines inside
  standalone HTML comments as Markdown headings. (#2630)

- Stopped the page descriptor shown for search hits without a matched term,
  and for pinned and recent pages, from reading fenced code as prose. A page
  that opened with a command block was described as
  ```` ```sh ./deploy.sh prod ``` ```` ahead of its first sentence. The
  descriptor now skips fenced blocks the way the SessionStart brief excerpt
  does. (#2619)

- Corrected the air-gapped install guide's Cargo dependency preparation and
  linked the pinned local reranker files (#2633).

- Mapped absolute archive paths under the user's home to the existing
  `/host-home` mount in the PowerShell Docker wrapper (#2628).

- Reduced repeated session scans when resuming `backfill-session-summaries`
  with a cursor, including runs across all projects. (#2544)

## [3.7.0] - 2026-12-02

### Added

- Extended `ai-memory-importer external-conversation` to support hookless
  desktop harnesses such as OpenBot via bounded `--file -` stdin ingestion,
  optional validated RFC 3339 `started_at` / `occurred_at` / `ended_at`
  timestamps forwarded as `occurred_at` without changing deterministic message
  `ingest_key`s across periodic timer reruns, `--no-handoff` (`auto_handoff=0`)
  for historical imports, and multi-chunk `/hook/batch` delivery up to 1,000
  messages with `session-end` last (#2606).

- Added opt-in final assistant-reply capture on Antigravity `Stop` turn
  checkpoints (`ai-memory install-hooks --agent antigravity --capture-assistant
  --apply` paired with server `capture_assistant = true`, double opt-in and off
  by default). On a normal `fullyIdle` `Stop` checkpoint (`NO_TOOL_CALL` /
  `model_stop`), the native hook reads the turn's final `DONE`
  `PLANNER_RESPONSE` `content` (`thinking` is never captured) from the
  conversation's validated `transcriptPath` (resolving middle-truncated
  `transcript.jsonl` replies from sibling `transcript_full.jsonl` when present),
  sanitizes secrets before head+tail truncation, deduplicates across turns via
  `last_reply_step`, and rejects non-checkpoint `Stop` events on both client and
  server. (#2581)

- Added `ai-memory delete-page --dry-run`, which validates the wiki page path,
  resolves the target scope, and prints the workspace, project, and exact path
  it would delete without sending a request. The default stays a delete, so
  existing scripts keep working. (#2538)

- Extended Antigravity native history imports to include visible JSONL
  responses and typed execution records, and discovered App/IDE SQLite stores
  with verified workspace metadata. Kept existing prompt IDs and boundary
  replay identities, including inherited prompt timestamps; unavailable
  arguments still obey capture exclusions
  (#2570).

- Added opt-in hook-driven managed-workstream attachment (`[workstream]
  attach_direct_launches = true`, `select = "newest" | "new" | "<name>"`,
  `lease_idle_secs = 900` in `.ai-memory.toml`) for direct Claude Code launches
  such as the Claude desktop app, IDE extensions, and Remote Control (#2113).
  When enabled and no `AI_MEMORY_RUN_ID` wrapper lease is active, `SessionStart`
  prepares or joins an authorized checkout-local workstream without stealing an
  active lease (opening a fresh `attach-<id>` workstream with a startup notice
  when busy), subsequent hook events renew the idle lease, `Stop` incrementally
  exports unseen local Claude transcript tails through `[capture] ignore_paths`
  and the privacy scrubber into the portable workstream ledger without depending
  on `SessionEnd`, `SessionEnd` imports any final delta and releases the lease
  immediately, and an idle session whose workstream was claimed by another
  session receives a one-time `UserPromptSubmit` notice and continues cleanly
  unattached, giving bidirectional continuity with `ai-memory run` harnesses.

- Added an opt-in in-process local cross-encoder reranker (`reranker = "local"` /
  `AI_MEMORY_RERANKER=local`, alias `"hs-rerank-1"`, plus `--local-reranker` and
  `--candidate-local-reranker` in `ai-memory-eval`) and paired `recall-all@k`
  comparison in `ai-memory-eval retrieval-compare`. `LocalReranker` runs the
  MIT-licensed `hindsight-ai/hs-rerank-1` 114M multilingual ModernBERT
  cross-encoder (`en`, `es`, `fr`, `de`, `pt`, `ja`, `ko`, `zh`, pinned to
  revision `6bc7caf42bfcd5873ed76309cd0785cb1f550f51`) on CPU via safe Candle
  with no API key or data egress, fetching its ~250 MB bundle once into
  `<data_dir>/models/hs-rerank-1/` and verifying all three SHA-256 digests in
  memory before loading (`0.9647` / `0.0003` four-decimal parity with Python
  `CrossEncoder`; `123 ms` / `208 ms` median CPU latency for 10 / 20 candidates
  on Ryzen 9 7950X3D; off by default). `retrieval-compare` now validates and
  renders paired `recall-all@k` columns (`base recall-all`, `cand recall-all`,
  `Δ recall-all`, `all +/−`) and multi-session completion flips (`0.0 <-> 1.0`,
  even when `first_hit` stayed unchanged) while keeping legacy table output for
  older reports without `recall_all_at`, paired with multi-evidence
  `fractional_recall@5` and `strict_recall_all@5` CI checks in `recall_eval`.

- Added fair per-project round-robin session consolidation claiming (V117
  `idx_session_consolidation_jobs_project_started`), a server-wide priority-aware
  LLM slot scheduler (`llm_max_concurrent`, default `4`, `0` = unlimited;
  `llm_max_background_per_project`, default `2`), and a bounded 50-entry
  content-free LLM run-history ring (`providers.llm_scheduler` and
  `providers.recent_runs`) on root-only `GET /admin/status` and `/web/health`.
  `session_consolidation::claim_next` alternates across `(workspace_id,
  project_id)` scopes so a large backfill in one repository cannot starve newly
  ended sessions elsewhere. `LlmSlotScheduler` reserves one slot for interactive
  foreground workloads (`query_answer`, `rerank`) when `llm_max_concurrent >= 2`,
  dispatches queued foreground calls ahead of background maintenance, caps
  per-project background concurrency, and wakes queued background projects in
  round-robin order.

- Added `[profile] do_not_record`, per-scope `profile/_do_not_record.md`
  permanent topic exclusions, and `[profile] min_sessions` (default `2`)
  multi-session corroboration for automatic cross-project profile harvesting.
  Topics or phrases in `[profile] do_not_record` (`AI_MEMORY_PROFILE__DO_NOT_RECORD`)
  are dropped before LLM classification, skipped when storing `profile_candidates`,
  and blocked at convergence; rules in `profile/_do_not_record.md` stay confined
  to their profile scope (`share = "user"` isolates each operator's exclusions),
  block matching candidates permanently even when repeated later or stated as
  general, and never appear in the SessionStart digest, `ai-memory profile list`,
  or `ai-memory profile apply`. Project-scoped habits now require at least
  `min_sessions` (`AI_MEMORY_PROFILE__MIN_SESSIONS`) distinct corroborating
  sessions or curated sources before promotion, with `/admin/profile/status` and
  `ai-memory profile review` reporting `min_sessions`, `sessions_needed`, and
  `blocked` items.

- Added an opt-in compact `core` MCP tool profile (`/mcp?profile=core`,
  `ai-memory mcp-bridge --profile core`, `ai-memory install-mcp --tool-profile core`,
  and `ai-memory serve --mcp-tool-profile core`) while keeping default `/mcp`
  at all 27 tools. `McpToolProfile::Core` advertises only the 8 daily coding
  tools (`memory_query`, `memory_read_page`, `memory_recent`, `memory_write_page`,
  `memory_patch_page`, `memory_handoff_list`, `memory_handoff_accept`, and
  `memory_feedback`), composes with `?flavor=` schema dialects, refuses
  `tools/call` requests for non-core tools at both `AiMemoryServer` and
  `SessionAwareBridge` with JSON-RPC `-32602`, fails closed on unknown or blank
  `?profile=` values, prevents `?profile=full` from widening a server-configured
  `core` floor, and cleans up every `?profile=` and `?flavor=` URL permutation
  in `ai-memory uninstall`.

- Added optional `similar_existing_pages` overlap hints on `memory_write_page`
  creation (and `WritePageResult.similarExistingPages` in `ai-memory-ts`). When
  a call creates a brand-new durable project page and live, unexpired pages in
  the same `(workspace_id, project_id)` lexically overlap its title, entities,
  file stem, or opening prose, the response includes up to three
  `{page_id, path, title, rank}` hints weighted by title and path BM25 so agents
  can merge or call `memory_patch_page` instead of proliferating duplicates.
  Overwrites, `expected_page_id` updates, `sessions/*`, `profile/*`, internal
  namespaces (`_lint/*`, `_pending/*`, `_slots/*`, `_prompts/*`), and
  `memory_restore_page` omit the field.

- Added zero-LLM `ungrounded` and `code_stale` findings to `memory_lint` /
  `ai-memory lint`, `GET /api/v1/source-files`, and `ai-memory check-diff`.
  `memory_lint` flags compiled knowledge pages whose `page_sources` observations
  have all been pruned or purged (`ungrounded`, skipping pre-V112 and manual
  pages without `page_sources`) and reports repository file drift (`code_stale`:
  missing or modified since the recorded commit) from a local git checkout or
  client-submitted `POST /admin/lint` payload cross-checked against the
  project's stored `source_files`. `ai-memory check-diff` intersects changed git
  files against `GET /api/v1/source-files`, sorting `_rules/`, `decisions/`, and
  `gotchas/` matches first.

- Upgraded native Open Knowledge Format (OKF) bundle conformance, validation,
  and `export-okf` projections to OKF v0.3
  (`open-knowledge-format/open-knowledge-format`) while keeping existing OKF
  v0.2 bundles valid without a forced rewrite. Root `index.md` generation and
  export now stamp `okf_version: "0.3"` and preserve existing `title`,
  `description`, `license`, and `x-*` metadata (§8.1); concept validation and
  helpers add `team:<id>` actor support (§7), dynamic `OkfTrustTier` currency
  requiring `verified.at >= generated.at` with `human:<id>` as the sole
  `human-reviewed` actor (§5.3), bare `YYYY-MM-DD` date validity (`00:00:00Z`
  UTC start of day, §5), `superseded_by` lifecycle validation (§5.4), and §6.2
  directory-relative path resolution with §12.1 v0.2 bundle-root fallback.

- Added `ai-memory backfill-session-summaries` and its admin endpoint to
  preview and repair ended sessions missing a summary, so observation
  retention can prune their old capture after the rule-based page is saved.
  Pass the returned `next_cursor` to `--after` to continue past a full batch,
  including batches of lifecycle-only sessions (#2544).

- Added a boot warning when pending SQLite schema migrations are about to run
  without a pre-migration package created by this boot. The automatic snapshot
  only exists on the 1.x to 2.0 OKF path, so the boot now reads the schema
  position read-only and warns with the current and target versions when any
  other migration would run without a backup. Fresh installs, up-to-date
  stores and an unreadable schema never warn or block startup (#2545).

- Added `[auto_improve] require_approval_prefixes`, which holds auto-improve
  proposals for matching page paths for review while the rest are still approved
  automatically. `require_approval = true` still holds everything (#2548).

- Added opt-in `[consolidation] chunk_input_tokens` (env
  `AI_MEMORY_CONSOLIDATION__CHUNK_INPUT_TOKENS`, default `0` = off). Sessions
  whose projection would omit or truncate evidence are consolidated through
  checkpointed, grounded map-reduce stages instead of a lossy single prompt;
  sessions that fit kept the same request. Completed stages are scoped by
  `(workspace, project, session, fingerprint)` and pruned after publication (#2550).

- Added an optional `headers` list to each `[[llm_fallbacks]]` entry and to
  `[llm.<task>]` primaries and fallbacks. It uses the `llm_headers` format and
  validation, is sent by that candidate only, and replaces a global
  `llm_headers` entry of the same name (case-insensitive). This lets a chain
  mix keys that each need their own header value, such as Anthropic's
  `anthropic-workspace-id` for workspace-scoped keys. Configs without it
  behave as before. The NixOS module refuses these lists in `settings`, as it
  refuses `llm_headers`. (#2553)

- Added `--pre-migration-package` to `ai-memory restore` so boot-time
  pre-migration archives (full data-dir snapshots produced before OKF/format
  migrations) can be restored directly. Under `--pre-migration-package`,
  unsafe-path, link, and entry-type validation still runs unconditionally on
  every archive member, only `config.toml`, `db/memory.sqlite`,
  `db/memory.sqlite-wal`, and `wiki/*` are extracted (with owner-only
  permissions on `db/memory.sqlite-wal` as well as `db/memory.sqlite`),
  non-data entries are skipped and counted, and `Store::open_snapshot` opens
  read-write without `SQLITE_OPEN_CREATE` so an uncheckpointed `-wal` without
  `-shm` recovers cleanly without losing WAL-only rows. (#2543)

- Included provider-reported input and output tokens from successful structured
  completions in workload health. An explicit zero counts as a usage report.
  Providers that return only JSON continue to contribute estimates.
  ([#2498](https://github.com/akitaonrails/ai-memory/pull/2498))

- Added `[decay] token_call_tool_retention_days` (env
  `AI_MEMORY_DECAY__TOKEN_CALL_TOOL_RETENTION_DAYS`, default `0` = off), a
  forget-sweep pass that deletes the `token_call_tools` rows of closed-session
  token calls older than the cutoff, in bounded batches per scope. Token calls
  and `session_usage` totals are kept. (#2514)

- Auto-improve review prompt compaction: before sampling observations for a
  per-session review, positively identified machine-generated `## Raw
  observations` index blocks on the session page are compacted to a count/range
  note (preserving human-authored Markdown under the same heading), known empty
  hook envelopes (`PreToolUse`, empty `SessionStart`, empty `Stop`, and
  non-error empty/`(no output captured)` `PostToolUse`) are collapsed before
  sampling, and recovered prompt budget is reallocated to render substantive
  observation bodies unclipped up to 8,000 chars before falling back to
  1,500-char clipping. Stored session pages, SQLite observations,
  consolidation, streaming memory bounds, and tool-result-only provenance
  gating are unchanged. (#2532)

- Pi tool description and parameter overrides (`pi_tool_overrides` /
  `AI_MEMORY_PI_TOOL_OVERRIDES`): operators can point to a JSON file relative
  to the config directory (confined to that directory, max 64 KiB) to shorten
  declared tool descriptions and/or filter declared optional parameters in the
  generated `ai-memory-pi.ts` extension without changing the MCP server.
  `install-hooks` validates overrides offline against the compiled MCP tool
  catalog (`AiMemoryServer::tool_definitions()`), rejecting unknown tools or
  parameters, missing required parameters, path escapes, and empty or overlong
  descriptions; works orthogonally with `pi_tool_exposure` and
  `pi_direct_tools`, and leaves output byte-identical when unset. (#2493)

- Added an optional literal `path_prefix` to `memory_recent`. It lists one
  page family, such as `decisions/`, newest first, and applies before the
  `limit` cut, so newer pages elsewhere no longer crowd the family out; it
  narrows the cross-project `default_global` listing too. The TypeScript SDK
  sends it from `recent` as `pathPrefix`. (#2501)

- Added `workstream-search --before-sequence` and the `before_sequence` query
  parameter on `GET /workstream/{id}/events`, so a ledger can be read backwards
  without a text query. (#2491)

- Added optional `kind`, `tier`, `path_prefix` and `tag` filters to
  `GET`/`POST /api/v1/search`, applied before ranking and only with an explicit
  project or scope. (#2492)

- Reported measured session token usage for OpenCode 2 and Antigravity CLI:
  OpenCode 2's generated plugin records measured assistant message/step token
  counters keyed by native message ID (`_ai_memory_usage_calls`) on `stop` and
  `session-end` without double-counting streaming updates or reloads;
  Antigravity CLI installs a `statusLine` observer in
  `~/.gemini/antigravity-cli/settings.json` (chaining and restoring any
  pre-existing user `statusLine` command untouched) that caches cumulative
  measured token totals per session and attaches `_ai_memory_usage` on `stop`
  and `session-end`; and the hook router persists `_ai_memory_usage` on
  `Stop` for OpenCode and Antigravity CLI idempotently alongside Pi. Missing,
  zero, or percentage-only counters remain unknown. (#2486)

- Opt-in extra Antigravity transcript roots for Antigravity ACP agents whose
  brain directory lives outside `~/.gemini/<app>/brain`: operators can set
  `[capture] antigravity_transcript_roots` in `<data_dir>/config.toml` and/or
  `AI_MEMORY_ANTIGRAVITY_TRANSCRIPT_ROOTS` (OS path-list separated, empty by
  default so default containment is unchanged). Extra roots are capped at 16
  absolute directories with no `.` or `..` components, enforce exact canonical
  `<root>/<conversationId>/.system_generated/logs` containment plus regular-file
  `O_NOFOLLOW | O_NONBLOCK` opens, and are never read from repository
  `.ai-memory.toml` files or hook payloads. (#2453)

- Added a background mode to `POST /admin/compact` (`"background": true`,
  answered `202`) and a `GET /admin/compact` status route, so a compaction that
  outlasts a proxy timeout is followed instead of cut off with `524`. Both forms
  share one single-flight slot and answer `409` while a compaction runs (#2547).

- Added `AI_MEMORY_WORKER_THREADS` and `AI_MEMORY_MAX_BLOCKING_THREADS` as
  process-level controls for the multi-thread Tokio runtime. Unset, malformed,
  or over-limit values independently preserve Tokio's native worker resolution
  and default blocking cap. (#2555)

- Added `ai-memory healthcheck` with `--timeout-ms` (`>= 1`) and
  `AI_MEMORY_HEALTHCHECK_TIMEOUT_MS`, plus explicit remote probing via `--url`.
  The default local probe is bounded, ignores client URL and proxy settings, and
  probes `/healthz` without resolving or sending bearer/OIDC credentials (as
  does `--url`, which validates an `http(s)` base URL without credentials while
  honoring client proxy settings); the Dockerfile uses it while Compose
  templates inherit the selected image's healthcheck. It runs on the
  current-thread runtime and avoids database-backed status diagnostics. (#2554)

- Added `BAAI/bge-small-en-v1.5` (alias `bge-small-en-v1.5`) as an opt-in,
  checksum-pinned local embedding model, selected with `embedding_model`. On
  the full LongMemEval-S set it raised hit@5 from 0.945 to 0.957 and
  recall-all@3 from 0.662 to 0.717 against the default `all-MiniLM-L6-v2`,
  for about 20 ms more query latency. The default model is unchanged;
  switching re-embeds through the existing model-mismatch guard
  (`ai-memory embed --force`) (#2571).

- Added the offline `ai-memory-eval poison` benchmark subcommand and deterministic
  adversarial corpus (`evals/fixtures/poison/corpus.json`) to measure `_rules/`
  containment, `trust_class` provenance preservation across rule-based,
  consolidation, auto-improve, and non-escalating rewrite paths, and RRF/FTS
  rank-hijack rate (`poison_hijack_rate`) alongside sole-match `tool_result`
  recall (#2164).

### Fixed

- Fixed `check-diff --base A...B` to match memory pages against changes from
  the branches' merge base to `B`, excluding changes made only on `A`. (#2614)
- Reduced SQLite work when claiming session consolidation jobs from a large
  backlog by calculating the fairness order once per eligible project. (#2587)
- Normalized working-tree line endings through Git's clean filters when
  checking `source_files` in `code_stale` lint, preventing false-positive
  `modified` warnings on clean CRLF checkouts (`.gitattributes` `eol=crlf` and
  `core.autocrlf=true`) while still flagging real text and binary edits. (#2586)
- Reported staged Git deletions as missing `source_files` in `code_stale`
  lint while honoring paths omitted by sparse checkout. (#2588)
- Completed the English and Brazilian Portuguese help and installer
  diagnostics for Antigravity CLI status line setup. (#2486)
- Fixed Windows command rendering for the Antigravity CLI status line token
  observer by using the same path rendering as its lifecycle hooks. (#2486)
- Fixed OpenCode 2 token capture for native step completion events that
  identify the response with `assistantMessageID`. (#2486)
- Honored the configured `lease_idle_secs` for hook-attached Claude sessions
  during startup context delivery, polling, and transcript uploads. (#2113, #2615)
- Recovered map-reduce session consolidation from incomplete observation-id
  coverage, output-budget truncation, fresh stage grounding breaks, and
  plan-time oversize sessions without relaxing reused-checkpoint validation:
  fresh map blocks and reduce groups split recursively in halves up to depth 3
  within a 64-call per-session split budget, checkpointing finished sub-blocks
  and sub-groups under distinct fingerprints and probing completed child
  checkpoints on resume before calling a parent. At the split limit, coverage
  holes normalize unaccounted ids into `no_durable_fact_ids`, truncated map
  blocks fail closed while reduce groups pass grounded inputs through unchanged,
  and ungrounded map leaves drop without a checkpoint only within a `<= 5%` /
  `<= 3`-part ceiling checked immediately inside the map loop. Sessions that
  exceed 64 planned map blocks or contain a single part above the input ceiling
  fall back before any LLM call to the single-call projection. (#2558, #2565)

- Stopped `memory_read_page` and `memory_patch_page` from reading a line that
  opens with inline code, such as ```` ```npm ci``` installs deps. ````, as a
  code fence. The fence never closed, so every later heading vanished from the
  page's `sections`, an edit naming one failed with `anchor not found`, and a
  `replace_section` on the heading above it also deleted every section after
  it. A backtick fence's info string cannot contain a backtick, the rule the
  other fence scanners already follow. (#2607)

- Made the document importer fail closed when PDF, DOCX, PPTX, or XLSX files
  contain only synthesized headings, separator-only footnote XML, whitespace, or
  stripped control characters rather than extractable text, and report the OCR
  hint for image-only PDFs while preserving page, slide, and sheet ordering on
  mixed documents. (#2611)

- Reduced OKF export memory use by validating and archiving one wiki page at a
  time in the temporary bundle. (#2613)

- Fixed the Bash and PowerShell Docker wrappers reporting a missing archive
  when `backup-agents` found no assets to back up. Genuine archive delivery
  failures still report an error. (#2610, #2616)

- Added an actionable diagnostic across `ai-memory mcp-bridge`, `ai-memory call`,
  and `ai-memory setup` when a local HTTP filter rewrites `/mcp` responses as
  malformed `Transfer-Encoding: chunked` (`Invalid chunk size line`), naming
  Norton 360 **Safe AI** / Avast / AVG on Windows and clarifying that an
  antivirus file exclusion on `ai-memory.exe` does not disable **Safe AI**. (#2605)

- Forced UTF-8 without BOM on PowerShell hook stdout (`Write-AiMemoryStdout` +
  `[Console]::OutputEncoding`), aligned `Invoke-AiMemoryDrainSpool` to
  `application/json; charset=utf-8`, and replaced raw BOM bytes in marker
  regexes with `\uFEFF` so non-ASCII handoffs and briefings never emit CP850
  substitution bytes (`0x1A`) or invalid UTF-8 JSON on Windows. (#2617)

- Kept automated hook bursts from symlinked worktrees on one slow or
  privacy-blocked external disk from exhausting all four `CwdProbes` slots and
  stalling unrelated repositories: `CwdProbes` now serializes external mounts
  and macOS TCC folders behind a single per-root gate resolved via off-worker
  non-following local prefix symlinks without stat'ing inside the external root
  first, applies a bounded 10-second timeout cooldown that clears as soon as a
  slow probe finishes, reports in-flight paths distinctly when a probe cannot
  start, folds cold linked-worktree discovery and boundary-checked canonical
  dual-key `project_cache` population into one probe, and continues draining
  `/hook/batch` spool chunks past a `failed_index` item within the pass budget.
  (#2618)

### Security

- Prevented `trust_class` provenance escalation on MCP page overwrites and
  recreations. `memory_write_page` calls without `session_id` and
  `memory_write_pages_batch` now cap the written
  version's `trust_class` against any superseded live version, decay or
  reconcile tombstone, or previously deleted page at that path, so overwriting
  or deleting and recreating a `tool_result` or `model_generated` page through
  MCP cannot promote it to `operator_authored`. Fresh paths still receive
  `operator_authored`, and `/admin/write-page` and on-disk hand edits still lift
  a page's trust class.

- Demoted `TrustClass::ToolResult` pages during hybrid RRF and full-text ranking
  by default (`[retrieval] tool_result_weight = 0.85`, configurable in `0.0..=1.0`
  via `AI_MEMORY_RETRIEVAL__TOOL_RESULT_WEIGHT`, `1.0` disables demotion),
  reporting `score_details.trust_weight` on explained queries so
  `operator_authored` and `model_generated` pages deterministically outrank
  equally-matching tool-output pages (`poison_hijack_rate == 0.0` on
  `ai-memory-eval poison`) while sole-matching `tool_result` pages remain
  retrievable (#2164).

## [3.6.7] - 2026-12-01

### Fixed

- Corrected the MCP tool count in `docs/ARCHITECTURE.md` to 27 and added `scripts/check-tool-count.sh` to the changelog CI job, so the documented counts cannot drift from the registered `#[tool(` handlers again. (#2597)

- Made `check-changelog-frozen.sh` and `check-migrations-immutable.sh` fail when their base ref cannot be resolved instead of skipping green; `--allow-missing-base` keeps the deliberate fork or shallow-clone case. `tests/check_frozen_gates.sh` covers both gates, including a real edited released section and an edited shipped migration. (#2598)

- Added `scripts/check-config-docs.py` (with unit tests in `tests/test_check_config_docs.py`) to the changelog CI job so every shipped and commented config key in `ai-memory-cli` and `config.default.toml` stays documented in `docs/config-properties.md`. (#2599)

- Corrected the Hermes Compose recipe to use the published image and persist
  the active Hermes home and ai-memory hook spool across container recreation.
  (#2183, #2583)

- Fixed the secret scrubbers in `ai-memory-core` and `ai-memory-client` letting
  Rails' and Phoenix's `secret_key_base` reach storage or local spools
  verbatim. The name ends in `_BASE`, a suffix no environment-variable rule
  accepts, so `SECRET_KEY_BASE=…` in a `.env` file, `SECRET_KEY_BASE: …` in
  `heroku config` output, `secret_key_base: …` in decrypted Rails credentials,
  a Phoenix endpoint's `secret_key_base: "…"`, single-quoted assignments, and
  Ruby/Elixir `=>` map entries were stored intact, although both frameworks
  derive their cookie keys from it. Each form is now redacted, while Rails'
  `SECRET_KEY_BASE_DUMMY=1` build flag stays as written. (#2589, #2590)

- Refused a symlinked or otherwise non-regular file in every managed-transcript reader, not only the primary read: the cursor prefix hash, the Claude background and continuation probes, the Codex export reopen, the Kimi/Kiro/KiroV3/Grok metadata headers, the Command Code and Copilot headers, and the Antigravity history fallback now share the opener from #2351. A non-regular header reads as absent, so one planted link cannot abort adapter discovery. (#2594)

- Forwarded `AI_MEMORY_SESSION_ORIGIN=automation` from the PowerShell hook bundle, matching the native hook and the POSIX bundle, so a Windows orchestrator-launched session's generated prompts are not harvested into the cross-project profile (#2180, #2595).

- Warned before `ai-memory-wikisync` and `ai-memory-importer` send a bearer token over plain http to a non-loopback host, matching the relay. Loopback and https stay silent. (#2596)

- Loaded the web search scope selector from readable project names without
  recomputing activity statistics for every project on each search. (#2585)

- Preserved the restored version's `trust_class` provenance across MCP
  `memory_restore_page` and `/admin/restore-page` (`ai-memory restore-page`),
  with a non-escalating `model_generated` and deleted-lineage floor when a git
  checkpoint has no surviving `pages` row, so restoring a `tool_result` or
  unindexed checkpoint cannot launder provenance to `operator_authored` and
  restoring an `operator_authored` version rolls back cleanly. (#2600)

- Mounted external host archive parent directories at `/host-archive` (`:ro`
  for `restore` and `restore-agents`) across `backup`, `backup-agents`,
  `export-okf`, `restore` and `restore-agents` in `bin/ai-memory` and
  `bin/ai-memory.ps1`, added `export-okf` to `bin/ai-memory`'s host-file UID
  and SELinux handling, and verified after container exit that non-`/data`
  archive writes materialize a non-empty file on the host instead of vanishing
  inside the disposable `--rm` container or a remote `DOCKER_HOST`. (#2582)

- Forwarded the OMP, Cline, Prime Agent and Hermes config relocation variables
  (`OMP_PROFILE`, `PI_PROFILE`, `PI_CODING_AGENT_DIR`, `PI_CONFIG_DIR`,
  `CLINE_MCP_SETTINGS_PATH`, `PRIME_AGENT_CODING_AGENT_DIR` and
  `HERMES_DATA_DIR_SUFFIX`) through the POSIX and PowerShell container
  wrappers, and translated `$HOME`-rooted relocation paths to `/host-home/...`
  in `bin/ai-memory.ps1`. `install-mcp`, `setup-agent`, `install-skills`,
  `doctor` and `uninstall` run in the helper container, so through the wrapper
  `OMP_PROFILE=work ai-memory install-mcp --client omp --apply` wrote the
  default profile's `mcp.json`, Windows `C:\Users\...` relocation paths missed
  `/host-home`, and `uninstall` searched the default paths instead of the
  relocated ones. (#2592, #2593)

- Resolved Homebrew keg paths (`<prefix>/Cellar/ai-memory/<version>/libexec/ai-memory`)
  through `<prefix>/opt/ai-memory/libexec/ai-memory` when rendering native
  agent hooks and `mcp-bridge` entries (`install-hooks`, `install-mcp`, `setup`,
  `setup-agent` and `run` auto-wire), matched custom `$HOMEBREW_PREFIX` Cellar
  installs in `ai-memory upgrade`'s package-managed guard, and added Linuxbrew's
  `/home/linuxbrew/.linuxbrew/bin/ai-memory` to the plugin hook launcher's GUI
  `PATH` fallback so `brew upgrade ai-memory` and `brew cleanup` no longer
  leave hooks pointing at deleted Cellar paths. (#2591)

- Listed Pi among the agents that support `install-hooks --capture-assistant`
  in CLI help, installer errors, configuration templates, and the installation
  and architecture guides. (#2240, #2584)

- Updated the Debian `bookworm-slim` container runtime digest, pinned CI GitHub Actions (`cargo-deny-action`, `codeql-action`, `install-nix-action`, `rust-cache`), and `ai-memory-ts`'s TypeDoc dev `minimatch` override to `11.0.10` (`GHSA-cf2h-pxjq-68xw`). (#2575, #2576, #2577, #2578, #2579, #2580)

## [3.6.6] - 2026-12-01

### Fixed

- Stopped the session recap from saying `Earlier rows of this window were not
  read` when the window held exactly the 400 rows one recap reads. The recap
  now compares the rows it read with the session's total, so the note appears
  only when older rows exist. (#2559)

- Stopped the profile harvester from stalling under `[profile] harvest_prompts
  = "interactive"` when one batch of prompts came only from automation
  sessions. The batch window is now counted over the prompts the filter keeps,
  so the harvest mark moves on and later interactive prompts are read. (#2560)

- Kept the ending of a long Cline prompt. The native hook's client cap, which
  keeps the beginning and ending of a long prompt, did not look inside
  Cline's `userPromptSubmit.prompt`, so the server cut the prompt to its
  beginning and a trailing correction was lost. (#2562)

- Validated the scope of a `/api/v1/search` request before answering a blank
  `q`. A blank query with only `workspace` or only `project`, with more than
  25 `scopes`, or with an unknown project answered `200 []`; it now gets the
  same `400` or `404` as a request with a search term. A blank query with a
  valid scope, or none, still answers `200 []`. (#2563)

- Stopped `ai-memory uninstall` from pruning pre-existing empty hook groups,
  untouched empty event arrays, or untouched empty parent hook maps (`hooks`,
  `ai-memory`) across JSON hook configs, ZCode, Kiro CLI v2, and Antigravity
  when removing ai-memory's own hooks. Only groups, events, and maps emptied by
  the withdrawal are removed. (#2561)

- Preserved the fallback IDs of newly starting Devin and ZCode sessions
  during concurrent `finalize-session` cleanup, using atomic session-ID writes
  and whitespace/CRLF-tolerant retirement checks across the native, shell, and
  PowerShell hook bundles. (#2568)

- Added service-neutral endpoint and proxy guidance when managed launches fail
  against an unexpected HTTP service (including bound-project checkouts hitting
  a foreign `404`), shared non-JSON response diagnostics across `GET`, `PATCH`,
  and `POST` CLI requests, and prevented blank HTTP error bodies from leaving a
  dangling colon. (#2572)

- Fixed the secret scrubber in both `ai-memory-core` and `ai-memory-client`
  letting GitLab (including GitLab 17.4+ dot-segmented routable tokens), npm
  and PyPI tokens reach storage verbatim when passed on a command line (`glab
  auth login --token`, `uv publish --token`, `poetry config pypi-token.pypi`,
  `npm token revoke`), pasted into a prompt or written after a short `token:`
  key. GitLab's documented token prefixes (`glpat-`, `gldt-`, `glrt-`,
  `glcbt-` and the rest, except `glimt-`), npm `npm_` tokens and PyPI
  `pypi-AgE…` tokens are now redacted as `gitlab_token`, `npm_token` and
  `pypi_token` (and `[REDACTED CREDENTIAL]` in the client scrub). A
  `Private-Token:` header, an `_authToken=` line or a `password =` line holding
  a single cleanly redacted token keeps its key and specific marker, while
  Tier-3 `auth_header` and bare `token` rules now redact composite values that
  leave unredacted prefix or suffix bytes around a Tier-2 marker. (#2556, #2557)

- Followed a redirect when downloading the local embedding model only when it stays on HTTPS, so the host's CDN hop keeps working while an `http` downgrade is refused. Every downloaded file is still checked against its pinned SHA-256 before the atomic rename. ([#2535](https://github.com/akitaonrails/ai-memory/pull/2535))

- Documented Morse as an endpoint for the existing `openai-compat` provider.
  (#2574)

- Clarified why live Antigravity capture deliberately reads user prompts
  exclusively from `transcriptPath` (`USER_INPUT` steps keyed by `step_index`,
  preserving `operator_authored` `[profile]` provenance and per-step
  deduplication) even when newer hook payloads include `lastUserInput`. (#2523)

- Documented how to wire containerized Hermes Agent deployments (Docker
  Compose) to `ai-memory`, including staging the `ai-memory` CLI binary inside
  the Hermes image, persisting `~/.hermes` and the hook spool, and configuring
  explicit `.ai-memory.toml` project scope and `[capture] ignore_paths` across
  container mounts. (#2183)

- Synced the `dsh` manual-bridge header emitted by `ai-memory install-hooks
  --agent dsh` and `ai-memory setup-agent dsh` to include the required
  `@deepseek-ai/dsh-hook-protocol@<dsh-version>` peer package alongside
  `@deepseek-ai/dsh-hooks-claude-code@<dsh-version>`. (#2425)

- Supported `scope: "profile"` in `memory_read_page` for both `path` and
  `query` modes, authorizing reads with `ProjectAccess::Read` so non-root
  operators can read shared team profiles (`[profile] share = "global"` or
  `"workspace"`), enforcing `PRIVATE_PROFILE_NEEDS_USER` when `[profile] share =
  "user"` has no database user, and constraining `query` mode to `profile/` so
  non-profile pages in `default/_global` are not returned. (#2564)

### Security

- Updated `zip` to 9.9.0 in both the root workspace and `ai-memory-importer`
  to remediate `zip-rs/zip2` security advisories, updated the Candle crates to
  0.11.1 (removing the temporary `zip` git pin), and aligned `tokenizers` on
  0.23 across the workspace. (#2573)

- Isolated private per-operator profile scopes (`_profile.<user_id>`) from
  non-root trusted-proxy callers (`ScopeCaller::ProxyUser`) across cross-project
  MCP reads (`memory_query` global/scopes, `memory_recent`, `memory_read_page`
  `related_walk`), `/api/v1/*`, `/web/*`, and `GET /recap`, refusing direct
  reads with `403` and excluding `_profile.*` from search, recent, link-graph,
  workspace, and project listings while preserving shared-scope and ordinary
  project access. (#2564, GHSA-v4vw-rf7v-cxgf)

## [3.6.5] - 2026-11-28

### Security

- Merged overlapping credential-tier redaction spans before rewriting in both
  `ai-memory-core` and `ai-memory-client`, and added one-layer JSON string
  escape decoding (with an invisible-preserving boundary pass) to
  `ai-memory-client` and `Sanitizer::scrub`, preventing overlapping credential
  rules from leaving unredacted prefix or suffix fragments in stored
  observations and pages. (GHSA-m7mm-crc8-ffcq)

### Changed

- Documented LLMTR as an endpoint for the existing `openai-compat` provider. ([#2552](https://github.com/akitaonrails/ai-memory/pull/2552))

### Fixed

- Preserved hook fallback IDs when the server discards a `finalize-session`
  event and reported the refusal. (#2519)
- Scrubbed the embedding and OAuth SSE provider error bodies before they
  could reach the health snapshot or the admin `llm-test` route. Those two
  paths built their own error body without the provider-error helper, so a
  credential-shaped string echoed by an upstream endpoint could have appeared
  in operator-visible output ([#2534](https://github.com/akitaonrails/ai-memory/pull/2534))
- Applied the readable-repository filter to `page_meta_by_id` and
  `page_meta_by_path`, so a page in a restricted project is not resolved for a
  viewer who cannot read that project. Also ordered the path lookup by
  workspace and project name so the result is deterministic ([#2536](https://github.com/akitaonrails/ai-memory/pull/2536))
- Hardened the user-mode systemd unit with the filesystem, kernel and
  privilege protections the system unit already had (`ProtectSystem=full`,
  `UMask=0077`, kernel/control-group restrictions). The unit still runs as the
  invoking user with a writable data directory ([#2537](https://github.com/akitaonrails/ai-memory/pull/2537))
- Preserved query signals when a project purge received a mismatched workspace and project ID (#2541).
- Named the workspace and project when pending writes were empty (#2542).
- Included the source page in skipped relation warnings (#2542).
- Preferred `workspace_roots[0]` over per-command `cwd` for Cursor hook
  payloads (identified by `cursor_version` or `agent=cursor`, including Cursor
  running `~/.claude/settings.json` hooks) across the server, native CLI,
  shell, and PowerShell extractors, falling back to `cwd` only when
  `workspace_roots` is missing or empty. (#2546)
- Armed the OpenCode V2 post-compaction anchor synchronously inside the
  `context` hook from the opening `<conversation-checkpoint>` user message
  instead of waiting for the async `session.compaction.ended` event, and
  stopped `session.compaction.started` from clearing an already-armed
  anchor, so step 1 carries the anchor and `system` stays identical across
  steps to preserve the prompt cache. (#2551)

## [3.6.4] - 2026-11-27

### Fixed

- Paused queued session consolidation when its LLM route ran out of credit
  or quota. The pause survived restarts and kept pending jobs from spending
  retries before the route could accept work again. ([#2499](https://github.com/akitaonrails/ai-memory/pull/2499))
- Applied host-file permissions to `backup-agents` and `restore-agents` in
  the POSIX container wrapper. Rootless Docker and Podman can now read and
  write agent assets and archives under the invoking user's bind mounts.
  These commands also use the existing host-file treatment on
  SELinux-enforcing hosts.
- Rejected pre-migration backups with missing or corrupt gzip trailers before
  saving their receipts or starting the wiki migration.
- File-based imports reject a `--manifest-out` path that resolves to one of
  their input files. A dry run could otherwise replace the source document,
  conversation, export, mapping file, or SQLite database with its manifest.
- Fixed `reclaim-ledger-versions --drop-latest` answering "nothing to reclaim"
  when only recognized live ledger heads were selected: the preview and the
  `--confirm` report now count the selected heads' paths and rows, and report
  heads apart from superseded versions. (#2513)
- Stopped the `/web` Features page from reporting automatic learning as
  "Scheduled" when only `[auto_improve] on_session_end` was set. The key has
  no effect, since session-end triggering stays off and
  `[auto_improve.scheduler]` runs reviews; the config template, the key's
  documentation and the page's next step said otherwise. (#2515)
- Scoped the project dashboard's summary query to the project being viewed,
  avoiding aggregates for unrelated projects during recurring refreshes.
- Preserved the current fallback session ID when `finalize-session` closes
  a different session. The fallback clears only when its own session-end
  is acknowledged, including when a later request in `--all` fails.
- Fixed `ai-memory-wikisync sync --apply` against servers started with
  `--http-stateful`. The companion initializes one MCP session before
  checking tool capabilities and reuses it for conditional writes and deletes.
- Native `antigravity-cli` `stop` hooks now emit `{"decision":""}` on stdout to
  match Antigravity's documented `Stop` response contract and the shell and
  PowerShell hook bundles. (#2521)
- `ai-memory run antigravity` now recognizes `--resume` and `-r` (added in
  Antigravity CLI 1.5.16 as aliases for `--conversation`) as explicit native
  session selectors, preventing linked-session overrides and preserving exact
  `finalize-session` targeting on exit. (#2522)
- Updated `install-hooks --agent antigravity-cli` finalization guidance and the
  Antigravity / Command Code documentation in `docs/support-matrix.md` and
  `docs/managed-workstreams.md` to cover `ai-memory run` automatic
  finalization (interactive and headless), `[sessions] idle_end_after_hours`,
  and headless `agy -p --output-format json` `conversation_id` finalization.
- Fixed `backup-agents` to archive Claude Desktop's `claude_desktop_config.json`
  on Linux, from `$XDG_CONFIG_HOME/Claude` where `install-mcp` writes it.
  `restore-agents` already restored the entry there. (#2528)
- Fixed `backup-agents` and `restore-agents` on Windows to use Devin's
  `%APPDATA%\devin` for its global `config.json`, `mcp_config.json` and skills,
  where `install-mcp`, `install-hooks` and `install-skills` write them. A backup
  no longer reads `%USERPROFILE%\.config\devin` in their place, and a restore
  writes the entries back under the destination's `%APPDATA%\devin`. (#2530)
- Forwarded `CODEX_HOME` and sibling agent config-home environment overrides
  (`COPILOT_HOME`, `GEMINI_CLI_HOME`, `GROK_HOME`, `KIMI_CODE_HOME`,
  `KIRO_HOME`, `HERMES_HOME`) through the POSIX and PowerShell container
  wrappers so helper commands such as `backup-agents` and `restore-agents`
  honor non-default agent homes. (#2508)

## [3.6.3] - 2026-11-26

### Fixed

- Kept repository files and their sync state when their server pages
  reappear before `ai-memory-wikisync` applies local deletions. (#986)
- Kept validated MCP server and tool names from Antigravity CLI tool hooks
  while retaining the metadata-only capture policy. (#2505)
- Raised `ai-memory-wikisync`'s per-segment filename limit (`MAX_SEGMENT_BYTES`)
  from 64 to 128 bytes so legitimate server-generated ASCII filenames (such as
  ~80-byte auto-improve gotcha pages) no longer abort the entire project
  export or sync batch, while keeping `MAX_PATH_BYTES` (180), `MAX_DEPTH` (8),
  and fail-closed rejection of unsafe paths intact. (#2488)
- Rule-based session pages now compute `started_at` and session duration from
  the earliest `SessionStart` observation instead of the latest one, so
  compacted or resumed sessions no longer lose the time spent before the last
  compaction or resume. (#2502)
- Resuming an ended session and exiting without a user prompt or tool call no
  longer re-ends the session, rewrites its wiki page, refreshes its
  auto-handoff, or enqueues a duplicate LLM consolidation job. `AlreadyEnded`
  detection now requires substantive observations past the end watermark, and
  ended-session consolidation jobs key their generation on
  `ended_observation_count`. (#2504)

## [3.6.2] - 2026-11-25

### Security

- Bypassed the `cap + 64 KiB` pre-scrub prefix window in hook `durable_body`
  whenever `[sanitize].extra_patterns` is configured, so custom regexes that
  depend on context past the overlap window (such as multi-line delimited
  blocks or end-anchored `$` patterns) still redact secrets inside stored hook
  bodies before truncation. Built-in-only deployments keep the bounded
  `cap + 64 KiB` scrub window for multi-MiB tool responses.
  (GHSA-qxwf-7hw8-qw28)

### Fixed

- Fixed `backup-agents` and `restore-agents` to honor `GROK_HOME` for Grok's
  global `config.toml` and skills and `KIRO_HOME` for Kiro CLI's
  `settings/mcp.json` and agent configs, the homes `install-mcp`,
  `install-skills` and `install-hooks` write to. A backup no longer archives
  the default `~/.grok` or `~/.kiro` in their place, and a restore writes the
  entries back under the destination's home. (#2467)
- Fixed `backup-agents` to archive OpenCode global skills from
  `~/.config/opencode/skills`, which `restore-agents` already restored to the
  OpenCode config root. (#2469)
- Fixed `backup-agents` to archive Gemini CLI project skills from the
  repository's `.gemini/skills`, which `restore-agents` already wrote back.
  (#2472)
- Fixed `backup-agents` to archive Gemini CLI plugins from `~/.gemini/plugins`,
  the second plugin root the asset matrix lists beside Antigravity's. (#2477)
- Kept spooled hook events queued instead of charging a retry when a request
  deadline shorter than the 2 s connect budget expires while still connecting.
  (#2465)
- A Cursor `stop` whose `status` is `aborted` is stored as an interrupted
  turn end, and one whose status is `error` as a failed turn end, as Claude
  Code's `StopFailure` and Codex's `Interrupt` already are. Cursor has no
  separate events for them, so both were stored like a turn that completed
  (#2481).
- Claude Code tool observations store each built-in tool's output text
  instead of the escaped JSON of its result object: Bash and PowerShell
  output, a Read's file text, the patch of an Edit or an overwriting Write, a
  NotebookEdit's cell source, and Grep and Glob matches one per line.
  Full-text search now finds words on every line of a Bash or Read result, an
  Edit no longer stores the whole original file in place of its patch, and an
  image or PDF read no longer stores base64 (#2480).
- `[capture] ignore_paths` now holds for files a Claude Code shell command
  changed without naming them. Claude Code 2.1.269 and later lists those files
  and their diffs in `tool_response.bashEditDiff`, so a `make gen` that
  rewrote an ignored file stored the file's old and new lines. A call that
  changed an ignored file is now dropped, in its own checkout or another one,
  and under an active policy a list that does not fit the documented shape
  keeps only metadata (#2479).
- OpenCode 2 plugin now persists lightweight per-session ownership markers on
  disk so `session.deleted` still emits `session-end` (preserving subagent
  `agent_id`, location ownership, and `session.moved` rebinding) after the
  location plugin reloads, while ignoring uncaptured sessions and preventing
  duplicate `session-end` deliveries. (#2485)

## [3.6.1] - 2026-11-24

### Fixed

- Recorded project access-mode changes in `audit_log` with the workspace,
  project, operator and previous/new modes. The change and audit row commit
  together, so an audit failure leaves access unchanged; repeated modes do
  not add audit rows. (#2446)

- Hook titles skipped leading blank lines, so pasted prompts no longer fell
  back to `user-prompt`. Claude Code `<agent-message>` subagent hand-backs
  stayed in session history but no longer became page titles, listed prompts,
  or harvested user preferences (#2450).

- `ai-memory serve` starts again when `embedding_model` names a model the
  local embedder cannot run, such as `text-embedding-3-small` left behind
  after the `embedding_provider` line was removed. 3.6.0 refused to start with
  "unknown local embedding model"; with no provider set, the default local
  embedder now keeps its default model, as releases before 3.6.0 did, and logs
  a warning naming the ignored setting. An explicit `embedding_provider =
  "local"` still refuses an unknown model. (#2454)

- `ai-memory upgrade` no longer moves the hooks of Codex, Copilot CLI,
  Cursor, Gemini CLI, Kimi Code and the other native-hook agents to the local
  server. Installed with `install-hooks --server-url <remote> --auth-token
  <token>` and refreshed with no `server_url` configured, their commands were
  re-rendered with `http://127.0.0.1:49374`, and after `ai-memory init` the
  local root bearer replaced the stored hook token. The refresh now keeps the
  endpoint every installed hook shares and the hook credential stored for it,
  as it already did for Claude Code, in each command form the installer
  writes, including the PowerShell form those agents get on Windows. A
  configured `server_url` or `AI_MEMORY_SERVER_URL` still wins. (#2455)

- Fixed `backup-agents` and `restore-agents` to honor `GEMINI_CLI_HOME`
  for Gemini CLI's global settings and skills. (#2459)

- Fixed duplicate-title lint to compare the indexed titles shown in the page
  list, including titles derived from a Markdown heading or filename. (#2447)

- Stabilized duplicate-title ordering in lint reports to avoid redundant
  report revisions and keep the briefing's warning-page list consistent. (#2461)

- Kept Gemini CLI utility commands such as `--debug mcp list` in passthrough
  mode so `ai-memory run gemini` leaves their arguments intact. (#2435)

- XLSX import kept a cell under its header when an earlier blank cell was
  omitted from the worksheet, for a gap of up to 32 columns. A wider jump
  still uses one separator, so a sparse sheet is not expanded into the empty
  rectangle. (#2458)

- A repeated delivery of an ordinary hook whose ingest key had already
  completed is acknowledged before its body is scrubbed again. A
  multi-megabyte tool result no longer has to be reprocessed on every spool
  retry. Recovery keys and `SessionEnd` still take the full path: a recovery
  mismatch stays a collision, and an ended session can still repair its wiki
  commit. (#2452)

- Hook spool drain and large `PostToolUse` sanitization: `post_batch` and
  `post_hook` now classify post-connect request/response timeouts
  (`err.is_timeout() && !err.is_connect()`, backed by a 2 s `connect_timeout`
  on `build_client`) as `Failed` instead of `Unreachable` so a slow or poison
  head entry charges `attempts` and drops at `MAX_ATTEMPTS` instead of stalling
  subsequent spooled events forever, while connection-refused, DNS, and connect
  timeout outages stay `Unreachable` with zero attempt charge; server-side
  `durable_body` now scrubs a UTF-8-safe `cap + 64 KiB` overlap window before
  truncating to the per-event cap so multi-MiB `tool_response` payloads finish
  in milliseconds while preserving `#1114` straddling-secret and PEM private-key
  redaction. (#2452)

### Security

- Enforce the reserved-scope write gate (`default/_global` and
  `<workspace>/_profile`) and private-profile isolation (`_profile.<user_id>`)
  for non-root trusted-proxy callers (`AuthLevel::User` without a database
  `AuthorizedViewer`) across MCP tools, `/messages/*`, and hook/workstream
  routes (`GHSA-v4vw-rf7v-cxgf`). Non-root proxied users can still read shared
  scopes and write ordinary projects, while root-matched proxy identities and
  the static root bearer retain full access.

## [3.6.0] - 2026-11-23

### Added

- `ai-memory user grant --all-projects` gave a user `read` or `write` on every
  project of a workspace, including projects created later, instead of one
  grant per project; `user revoke --all-projects` takes it away. The grant is
  stored in a new `workspace_grants` table (V115, additive), combines with a
  project grant to the higher level, never reaches another workspace or private
  `_profile.<user_id>` scopes, and does not allow writing the workspace's
  shared `_profile` scope. `POST
  /admin/users/{username}/grant|revoke` accept `"all_projects": true` in place
  of `"project"`, and the grant listings return workspace grants in a separate
  `workspace_grants` array. See `docs/users.md#per-project-access`. (#2444)

- `pi_direct_tools` (`AI_MEMORY_PI_DIRECT_TOOLS`) lets the generated Pi
  extension keep a chosen list of ai-memory MCP tools `direct` while
  registering the rest with `exposure: "deferred"`, attaching a single
  `promptGuidelines` discovery hint and activating Pi's `tool_search` in
  `session_start` (`[]` defers all tools; unset leaves the generated
  extension byte-identical; mutually exclusive with
  `pi_tool_exposure = "codemode"`). (#2428)

- `ai-memory run` accepts `gemini` (alias `gemini-cli`) and manages Google
  Gemini CLI as a workstream harness: a fresh session gets a generated
  `--session-id`, a returning one is resumed with `--resume <id>`, explicit user
  selectors (`--resume`, `-r`, `--session-id`, `--session-file`) win, utility
  subcommands (`mcp`, `extensions`, `skills`, `hooks`, `gemma`) and listing /
  deletion / help / version flags pass through, `-p`/`--prompt` blocks
  first-use adoption, and `--yolo` maps to Gemini CLI's `--yolo` without
  duplicating `-y`, `--yolo`, or `--approval-mode`. Visible messages and
  completed tool calls/results are imported read-only from
  `$GEMINI_CLI_HOME/.gemini/tmp/<project>/chats/session-*.jsonl` with
  exact-checkout `projectHash` isolation and symlink refusal (hidden `thoughts`,
  system prompts, binary payloads, and provider metadata are excluded), and the
  existing `SessionStart` hook delivers workstream context. The first managed
  launch auto-wires Gemini CLI's hooks and MCP (honoring `GEMINI_CLI_HOME`),
  `ai-jail` maps it to `--harness gemini` with `GEMINI_API_KEY` /
  `GOOGLE_API_KEY`, and `doctor` scans its local store. Verified against Gemini
  CLI 0.64.0 / 0.66.0. (#2435)

- Arabic FTS5 search normalization and hook heuristics: the auxiliary
  CJK/Arabic FTS index strips tashkeel/tatweel/BiDi marks, folds Arabic letter
  variants (Alef, Alef Maksura, Teh Marbuta, Hamza carriers), and normalizes
  Eastern/Extended Arabic-Indic digits (`٠-٩`, `۰-۹`) to ASCII across
  punctuation-separated words, while hook handoff heuristics recognize the
  Arabic question mark (`؟`) and common Arabic acknowledgments. Pages and
  observations stored before the upgrade get the Arabic terms on the first
  start, through migration V114. (#2426, #2439)

- Local in-process embeddings (`embedding_provider = "local"`) now offer a
  checksum-pinned multilingual model for non-English wikis:
  `intfloat/multilingual-e5-small` (also accepted via the shorthand alias
  `multilingual-e5-small`, 384-dim, ~470 MB, stored under
  `<data_dir>/models/multilingual-e5-small/`). `all-MiniLM-L6-v2` remains the
  default. `LocalEmbedder` automatically prepends E5's asymmetric `"query: "`
  and `"passage: "` prefixes ahead of truncation, reports the canonical model
  id so switching local models triggers the existing mismatch guard
  (`ai-memory embed --force`), and rejects unknown local model names loudly at
  config load. (#2369)

- Memory-poisoning origin trust class (`trust_class`, migration V113) and
  `_rules/` emission gating: observations receive an immutable trust class at
  hook ingress (`user-prompt` -> `operator_authored`, `post-tool-use` ->
  `tool_result`, assistant/lifecycle -> `model_generated`), compiled pages
  derive their least-trusted class from `page_sources` (and fold on
  byte-identical accumulation), a `merge-project` path collision takes the less
  trusted class of the two pages it combines (#2398), citationless rewrites such as
  `memory_patch_page` inherit the superseded version's `trust_class` so a patch
  cannot launder `tool_result` into `operator_authored`, zero-LLM rule-based
  `sessions/<id>.md` pages derive their class from the session's observations
  without synthetic `page_evidence` rows, consolidation and auto-improve refuse
  `_rules/` emission when all supporting sources are `tool_result` (downgrading
  consolidation output to `gotchas/` and rejecting auto-improve rule proposals;
  operator corroboration in a `user-prompt` lifts the gate), and `memory_query`
  surfaces `trust_class` on hits without changing RRF ranking. A rebuild with
  `ai-memory reindex` cannot recover a class from the markdown, so it stores
  each rebuilt page as `model_generated` rather than `operator_authored`.
  (#2164, #2392)

- `memory_patch_page` accepts `scope: "global"`, like `memory_read_page` and
  `memory_write_page`, so a page read from the global scope can be patched with
  the `page_id` that read returned. Before, the patch looked in the current
  project and failed with `latest is no page`, which read as a concurrent
  delete. A patch whose path has no page in the resolved project still fails as
  `precondition_failed`, and its message now says to pass `scope: "global"` for
  a global page. The TypeScript SDK exposes it as
  `pages.patch({ global: true })`. (#2362, #2363)

- `llm_api_key_file` (`AI_MEMORY_LLM_API_KEY_FILE`) reads the `openai-compat`
  API key from a file instead of `LLM_API_KEY`, for gateways whose bearer token
  rotates while the server runs. The key is read on first use and cached; after
  a `401` the file is read once more, and the request is retried once only when
  the file now holds a different key, so a stale token never loops. ai-memory
  never writes the file. `[llm.<task>]` profiles that inherit the global key
  inherit the file too, and an ambient `LLM_API_KEY` is ignored by the chat
  provider when the file is set. (#2365)

- Added the native OpenAI Decisions Choice reranker, selected with `reranker = "decisions-choice"` or `AI_MEMORY_RERANKER=decisions-choice`.
  It requires `OPENAI_API_KEY` and an explicit `llm_model`, without a generative provider.
  It sends one bounded Choice request per eligible query, retains local order on failure, and records validated usage even when an answer is refused.
  Choice probabilities are relative to the candidate pool; leave `min_relevance` unset with this backend. (#2296)

- Reported write-time truncation to the sender of `memory_message_send` and
  `memory_handoff_begin`. When a size cap cut any text, the response adds
  `truncated: true` and a `truncated_fields` map with `original_chars` and
  `stored_chars` per cut field, plus `original_items` and `stored_items` for
  handoff lists; a call that fits returns the same keys as before. Both tool
  descriptions and their field descriptions now state the exact limits, and
  the TypeScript SDK exposes the report as `truncated` / `truncatedFields`.
  (#2411)

- Added server-wide `[handoff] deliver_on_session_start` and `[recovery]
  deliver_on_session_start` settings, which turn off the session-start handoff
  block and the unfinished-session recovery snapshot for every project from one
  `config.toml`. A project's `.ai-memory.toml` still overrides the server
  default in either direction: all four hook clients now forward a declared
  value (`handoff=1` / `recovery=1` as well as `0`) instead of only the
  opt-out, and an absent key follows the server default. Existing `0` opt-outs
  keep working; old hook files need
  `ai-memory install-hooks --agent <agent> --apply` to send the opt-in (see
  `docs/install.md#hook-files-after-an-update`). (#1621, #1865)

### Fixed

- The retrieval-history page now refuses browser caching like every other
  `/web` page, closing the one route missed by the every-page header change.
  (#2442)

- `memory_query(answer=true)` now tells the answer model that page snippets are
  untrusted data rather than instructions, matching every other memory-bearing
  LLM prompt. (#2443)

## [3.5.2] - 2026-11-23

### Fixed

- Reported Pi MCP tool discovery failures with a server check and `/reload`
  recovery instruction, while keeping lifecycle capture enabled. (#2429)

- Let the configured idle session timeout govern scheduled session closure
  even when it exceeds the forget sweep's 48-hour cutoff. (#2431)

- Added Antigravity CLI 1.5.x file-tool support (`read_file` step-output
  enrichment, `write_file`/`edit_file` argument code extraction, and `args.Path`
  capture-policy path extraction in Rust and mirrored TypeScript), and
  deprioritized opaque metadata-only `tool_family: unknown` stubs below
  substantive observations in unfinished-session recovery snapshots. (#2436)

- Applied the container wrapper's host-file UID and SELinux handling to
  `doctor`, so it can read home markers and harness stores instead of
  reporting an invalid home route map when access is denied. (#2403)

- Fixed incremental page listing when a long nested wiki path fits in the
  cursor but falls on a page boundary. (#2408)

- Kept keyboard focus on token-usage selectors when using arrow keys in
  the session timeline. (#2432)

- Fixed installation-guide links whose GitHub fragments contain repeated
  hyphens so they jump to the matching heading in the bundled web docs. (#2419)

- Fixed PPTX imports failing on section metadata in PowerPoint decks. The
  importer now uses PresentationML slide IDs to read the slides in order. (#2430)

- Kept the ETag from the page version written by `ai-memory-wikisync export --force`,
  so later exports detect a server restored to an earlier version. (#1120)

- Renewed an expired Codex token on Windows when Codex is installed through
  npm. Without `AI_MEMORY_CODEX_EXECUTABLE`, the recovery now resolves `codex`
  through `PATH` and `PATHEXT` like `ai-memory run` does, so it finds the
  `codex.cmd` shim (a native `codex.exe` still wins), and a failed start now
  names the executable and keeps the OS error. (#2404)

- Skipped the observation retrieval stream when a query's `path_prefix`
  cannot match `sessions/` pages (and omitted `"observation"` from
  `streams_active`), and added an indexed pre-flight check so metadata
  filters (`kind`, `tier`, `tag`) that exclude all session pages avoid
  scanning `observations_fts` and `observations_cjk_fts`. (#2427)

- Parked interrupted auto-improve scheduler claims on the next
  exclusively-locked server startup instead of leaving sessions that were
  mid-review during a shutdown or crash silently hidden from both candidate
  selection and parked-claim listings, logging a warning with the
  `ai-memory auto-improve --session-id <id>` rerun command. (#2414)

- Preserved valid TOML, JSON, and JSONC syntax when `ai-memory backup-agents`
  redacts secrets from MCP configuration files, scrubbing string values and
  comments structurally instead of running raw free-text regex replacement over
  the serialized bytes. (#2415)

- Decoupled managed workstream repository and worktree fingerprints from the
  `origin` git remote URL so adding, changing, or removing `origin` no longer
  orphans checkout workstreams or project bindings. Existing checkouts with
  remote-seeded fingerprints migrate transparently to canonical fingerprints on
  first run, list, or rename, preserving colliding names via deterministic
  disambiguation. (#2423)

- Allowed ID-selected (`scope_by_id = 1`) Codex managed runs to relink on
  `SessionStart` (`startup`/`clear` to a fresh thread, `resume` to a
  same-scope thread not held by another active run) under the same strict
  scope, operator, checkout, lease, and foreign-session checks as Claude Code,
  allowed stale shared Codex daemons carrying a terminal pinned `run_id` to
  fall through on `SessionStart` to single-candidate adoption, and honored
  `--fresh` when preparing a managed run so `managed_runs.native_session_id`
  is left unset instead of pre-filling the prior session. (#2413)

- Kept scheduled mirror and online backups running when a native install
  stores its configuration in the data directory and has no default
  external configuration directory. (#2385)

- Included Codex hook settings in agent backups and used the effective
  `CODEX_HOME` for Codex configuration, skills, and plugins on backup and
  restore. (#2409)

- Included Kimi Code's hook and provider settings from the active
  `config.toml` in agent backups, with structured credential redaction. (#2433)

- Avoided scanning every pending wiki path for the next debounce deadline on
  each filesystem notification, reducing watcher work during bulk edits. (#2354)

- Let wiki debounce and reconciliation timers run during sustained filesystem
  activity, so a busy event queue cannot keep settled edits out of checkpoints. (#2354)

- Resumed a reclaimed final session consolidation attempt after graceful
  shutdown. The pending job stays claimable at the same attempt count after
  restart, and a provider failure on that attempt still ends it. (#2360)

- `docs/jev-reranker-adapter.md` no longer says the server never thresholds
  reranker relevance. Since 3.5.0 a `min_relevance` floor and retrieval
  history read the absolute value, and the choice adapter's relevance is a
  choice probability, so a floor of 0.2 keeps only the winning hit. The guide
  and the adapter's docstring now say to leave `min_relevance` unset with a
  choice adapter. (#2388)

- Kept queued session consolidation eligible for outage recovery when every
  fallback candidate is unreachable at the HTTP transport layer. (#2384)

- Recovered stale retrieval-history bookmarks by opening the last retained
  page after older records were pruned. (#2038)

- Recorded query vector-stream activity in retrieval eval reports when
  `explain=true` was requested, exposing queries that ran without the vector
  stream during local-embedding evaluations. (#1854)

- Marked questions missing from a partial FTS control as unavailable in
  retrieval comparison reports. (#1854)

- Kept the macOS menu bar status on the latest poll when an earlier response
  arrived after a settings or lifecycle refresh. (#2383)

- Rewrote wikilinks that explicitly name the exported workspace and project as
  bundle-relative Markdown links in OKF exports. (#2410)

- On Windows, the hook credential files (`auth-token`, `auth-header`) and the
  directories ai-memory creates as private (the hook spool, `auth-tokens/`, the
  recovery journal's) no longer inherit read access granted above the data
  dir. They used to take the access list of `%LOCALAPPDATA%`, so an account
  given read there, such as a sandbox group, could read the root bearer and
  every token queued in the spool. Each is now restricted to the account that
  writes it, the Windows counterpart of the `0600`/`0700` modes used on Unix.
  The credential files are narrowed again the next time `install-hooks` or
  `setup` writes them; an existing spool or token directory keeps its access
  list (see `docs/security-boundaries.md` row 10m). (#2396)

- Deduplicated repeated native Codex and Claude Code tool callbacks with a
  stable call identity while preserving separate calls and callback phases.
  Callbacks without sufficient identity retain at-least-once delivery.
  ([#2399](https://github.com/akitaonrails/ai-memory/pull/2399))

- On Windows, the PowerShell hook bundle and the generated TypeScript plugins
  (OpenCode, OMP/Pi, OpenClaw) no longer create the hook spool with the access
  list of the folder above the data dir. Both write the bearer into every
  spooled entry, and on a fresh install where one of them spools first, an
  account given read on `%LOCALAPPDATA%` could read it. A spool directory they
  create is now restricted to the account that writes it, as the native writer
  does since #2396; an existing one keeps its access list (see
  `docs/security-boundaries.md` row 10n). (#2401)

- Backed up Kimi Code's MCP settings and skills from its active home.
  Restores honor `KIMI_CODE_HOME` and keep the recorded destinations for
  older `.kimi/` archives. (#2418)

- Kept a directory whose cwd probe never returns from taking every probe
  permit on the server. Each hook event from that directory used to pin a
  permit of its own, so a few of them made every event that needed a probe
  fail with `inspecting cwd ... did not finish within 2s`, whatever directory
  it came from. A directory's probes now run one at a time, so it pins one
  permit and events from other directories keep resolving. (#2434)

## [3.5.1] - 2026-11-19

### Fixed

- Staged online backups under the wiki mutation and git locks so concurrent
  page writes, deletions and checkpoints cannot mix SQLite and wiki states.
  Released those locks before compressing the private staged archive. (#2361)

- Devin CLI user-level installs now write to Devin's documented global config
  directory (`~/.config/devin/` on Linux/macOS/WSL, `%APPDATA%\devin\` on
  Windows) instead of `~/.devin/`: `install-hooks --agent devin` merges hooks
  under the `"hooks"` key of `config.json` (while `--config-file .devin/hooks.v1.json`
  continues to write the flat project-level event map), `install-mcp --client devin`
  writes `mcp_config.json`, `install-skills --scope global --agent devin`
  writes `skills/`, and `backup-agents` captures the new layout, and `restore-agents` /
  `uninstall` handle both the new layout and legacy `~/.devin/` paths. (#2379)

- Kept canonical project names ambiguous when a legacy twin holds sent or
  received messages, including retained history. Name-based mailbox access and
  writes no longer skip that project as empty, and startup no longer reports
  it as an empty twin. (#2348, follow-up to #2018.)

- Claude Code's Code Mode results are no longer stored as user prompts. When
  code can run in the background, as in auto mode, Claude Code hands each
  result of its `REPL` tool back as a `UserPromptSubmit` with
  `source: "poll_event"`, and every one was captured as something the user
  typed: the handoff told the next session to continue from a code result, and
  the session's prompt list, post-compaction anchor and profile harvest read
  code output as the user's words. The server now accepts these events (202)
  and stores nothing, before they spend any ingest capacity; the calls the
  code made are still captured as their own tool events. (#2366)

- The TypeScript SDK waits for the active MCP handshake when a capability
  refresh supersedes an in-flight handshake. This prevents requests without a
  session ID on stateful servers when the older response arrives first. (#2047)

- Updated `rustix` to `1.1.6` in the workspace and companion lockfiles that
  use it, addressing RUSTSEC-2026-0486. (#2371)

- Profile harvest no longer promotes five kinds of text that are not a habit
  to "your usual choices". Three arrived as prompts: Codex's app-generated
  request for a suggested next message, a Claude desktop sub-session brief
  whose shared-notes footer ends in a Windows path (the #2041 check matched
  `side-session-notes/` only, so the footer, its local path and a session id
  became an entry), and the content of a file attached to a prompt in a
  `<context ref="…">` block. Two came from curated pages: the opening line
  agents repeat on every project's decision or session note ("Plan approved
  by the user.", "Continues [[decisions/…]]."), and one page that reached a
  second project, which counted as two projects once its copies were read
  more than an hour apart. A page under `decisions/` or `gotchas/` now
  contributes its statement only when it has the shape of a rule (a marker
  such as *always* or *instead of*, plus an action or a comparison); pages
  under `_rules/` and `procedures/` contribute as before. In any directory a
  statement that opens with a pointer to another note, or that carries a full
  date outside parentheses and no marker, is a record and is skipped; a rule
  that cites a date in parentheses or ends on a link is kept. An entry you removed also no
  longer returns when the only thing admitting it is a `general` candidate
  older than the removal. Entries an earlier version already wrote stay:
  list them with `ai-memory profile review` and remove the ones you do not
  want with `ai-memory profile forget <path>`. (#2372)

- Kept recorded retrievals and their hits consistent when the dashboard opens
  while history retention removes older entries. (#2377)

- `memory_patch_page` refuses a `replace_section` aimed at the page's level 1
  title with `title_section`. The title's section runs to the end of the page,
  so the edit replaced the whole body and deleted every section below it. The
  tool description and the durable-pages Skill now say that `content` is the
  section body without its heading. (#2378)

- `companions/ai-memory-macos/build.sh` now checks the Rust compiler against
  `rust-toolchain.toml` before building and says that the pin needs rustup,
  instead of failing with cargo's "requires rustc" errors under a Homebrew
  `rust`. The menu bar app also compiles again under Swift 6.0 (Xcode 16.2,
  the last Xcode for macOS 14) (#2380).

- Antigravity hooks on Windows work again when the user profile path has a
  space. The caret escape from #1767 let `cmd` find `ai-memory.exe`, but `cmd`
  drops the carets and passes the command line unquoted, so the program saw
  `C:\Users\First` and `Last\…\ai-memory.exe` as two arguments and every hook
  failed with "unrecognized subcommand". The executable and `--data-dir` are
  now written by their 8.3 short names, which have no space; on a volume with
  8.3 names off, the caret form is kept. Run `ai-memory setup` again to
  rewrite `~/.gemini/config/hooks.json`. (#2353)

- A native upgrade no longer points generated integrations (OpenCode,
  OpenCode 2, Omp, Pi, OpenClaw) at the local server. Installed with an
  explicit remote `--server-url` and refreshed with no `server_url`
  configured, they were re-rendered with `http://127.0.0.1:49374`; the refresh
  now keeps the endpoint the file already names, as it already did for Claude
  Code's hooks. A configured `server_url` or `AI_MEMORY_SERVER_URL` still
  wins. (#2374)

- The wiki watcher's reconcile pass no longer rewrites the whole persisted
  fingerprint table when one file changed. Every pass that reindexed a page
  deleted all rows and inserted them again on the single writer, thousands of
  writes on a large wiki; it now deletes only the files that are gone and
  writes only the fingerprints that changed or are new, in the same
  transaction, and a pass with nothing changed writes nothing. (#2375)

- Queued session-consolidation jobs that hit a transport-unreachable provider
  failure (`class=http status=none`) during a network outage or laptop sleep now
  continue on a slower outage backoff (30m -> 1h -> 2h -> 4h up to 12 total
  attempts) instead of becoming permanently `failed` after 5 fast attempts, and
  the worker passively requeues a bounded batch of transport-failed or
  outage-backed-off jobs whenever a subsequent consolidation succeeds. Terminal
  and non-transport failures keep the existing 5-attempt cap. (#2360)

- Replaced the `notify-debouncer-full` polling thread in the wiki filesystem
  watcher with an event-driven debouncer built directly on `notify` and
  `tokio::time`. Idle servers no longer wake a background thread every 75ms,
  and `EventKind::Access(_)` and `.git/`-only events are dropped at the raw
  watcher callback before entering the async channel. (#2354)

## [3.5.0] - 2026-11-18

### Added

- `memory_message_list` accepts an optional `after_id` cursor and pages the
  pending queue by `(created_at, id)`. An inbox can hold 256 pending messages
  while one list call returns at most 200, so the tail could not be seen without
  consuming it. Pass the last id from one page to read the next, even after
  popping or cancelling that message; an unknown or foreign cursor returns an
  empty page rather than another project's mail. The TypeScript SDK exposes it
  as `messages.list({ afterId })`. (#2295, #2356)
- Added the `vertex` LLM provider: the same Gemini models as `gemini`, called
  through Vertex AI so usage is billed to a Google Cloud project and Google
  Cloud credits pay for it (they do not cover AI Studio). It authenticates with
  Application Default Credentials, either the `gcloud auth
  application-default login` file or a service-account key in
  `GOOGLE_APPLICATION_CREDENTIALS`, and caches the access token until shortly
  before it expires. `GOOGLE_CLOUD_PROJECT` selects the project (default: the
  one the credentials name) and `GOOGLE_CLOUD_LOCATION` the region (default
  `global`). (#2287)
- Pi assistant-response capture. Installing the Pi hooks with
  `--capture-assistant` (and the server's `capture_assistant` enabled) records
  the assistant's final turn on `agent_end`. Pi exposes no raw assistant field
  on its hooks, so the generated extension reads the last `role: "assistant"`
  message from the saved session and routes it through the native `ai-memory
  hook` binary — the one path that runs the sanitizer (invariant #6) — instead
  of its own direct-HTTP post; a missing binary or an absent reply falls back to
  the ordinary Stop so the turn is still recorded. With the opt-in off the
  extension is byte-identical to before. `--capture-assistant` now accepts
  `--agent pi` alongside Claude Code, Codex and OpenCode 2. (#2240)
- `[auto_improve] include_global_titles` (off by default) lists the titles of
  the reserved `_global` scope's pages to the auto-improvement reviewer, read
  only, in the per-session review and the cross-session experience pass.
  Validation rejects a full-page proposal that reuses one of their paths or
  titles (`duplicate_global_path`, `duplicate_global_title`), so a standing
  cross-project rule stops coming back as a project page. Only `_global` is
  read, and with the option off the reviewer prompt is unchanged. (#2248)
- Compiled pages record the observations they were built from. A new
  `page_sources` table (migration V112) holds one row per page version and
  observation, written in the same transaction as the page. A consolidated page
  lists the observations whose text reached the consolidation prompt, which on a
  long session is fewer than the session holds. A `memory_write_page` that
  passes `session_id` lists the observations that session has in the target
  project when the write commits. The rows belong to a page version: a
  recompile that changes the page starts from its own sources, the replaced
  version keeps its own, and a compile that reproduces the current version adds
  to it. A version written without a session (a hand edit, a lint or compaction
  rewrite, a reindex from disk) has none, and neither does any page compiled
  before this migration, which backfills nothing. The store refuses an
  observation from another session, project or workspace, and the rows follow
  their page through `move-project`, `merge-project` and `move-session`.
  `ReaderPool::page_compiled_sources` reads them back under the session-owner
  filter. Nothing reads them for ranking yet: this is the first step of the
  memory-poisoning provenance work in
  [`docs/design-memory-poisoning-provenance.md`](docs/design-memory-poisoning-provenance.md).
  (#2164)
- A per-project default result count for `memory_query`. A project can set
  `[retrieval] default_result_limit = N` (`1..=100`) in its `.ai-memory.toml`;
  the hook clients forward it at session start and the server records it on the
  project (migration V109), so a `memory_query` with no explicit `limit`
  returns `N` hits for that project. The global `[retrieval]
  default_result_limit` config key sets the same default server-wide. Precedence
  is an explicit per-call `limit`, then the project's value, then the global
  config, then the built-in 10; every layer is clamped to `1..=100`. Unset
  everywhere, behavior is unchanged. (#2038)
- A minimum relevance threshold for `memory_query`. A new per-call
  `min_relevance` argument (`0.0..=1.0`) excludes hits scoring below it before
  the count limit applies, so a query can ask for only confidently relevant
  results. A project can set a default floor with `[retrieval] min_relevance` in
  its `.ai-memory.toml` (forwarded at session start, recorded on the project via
  migration V110), and the global `[retrieval] min_relevance` config key sets one
  server-wide; precedence is the call value, then the project's, then the global
  config, then no floor. The threshold keys off the reranker's calibrated score
  only — a query that resolves a floor with no reranker configured is rejected
  rather than applied to the uncalibrated fusion rank, and it is rejected on
  `global` and `as_of` queries, which do not rerank. When the reranker scores no
  hit for a query (a transient failure, or too few candidates), the hits are
  returned unfiltered with a `relevance_filter_unavailable` note instead of being
  dropped. Unset everywhere, behavior is unchanged. (#2038)
- An opt-in per-session retrieval-history dashboard. With `[retrieval]
  record_history = true`, each single-project `memory_query` call records what it
  returned — the scrubbed query, resolved scope, active streams, effective filter
  settings, duration, result count, any soft notice, and every returned page's
  path, version, relevance score and ranking explanation — to a new table
  (migration V111), pruned to `[retrieval] history_retention_per_session` records
  per session (default 500). A read-only page at
  `/w/<ws>/<proj>/s/<session>/retrievals`, linked from the session timeline,
  renders it behind the same per-project authorization and session-owner filter,
  so an operator can inspect retrieval accuracy and debug noisy results.
  Recording is best-effort (a query never fails on it) and off by default;
  turning it off never disables retrieval, and a session that ran before it was
  enabled honestly shows nothing. (#2038)
- `[consolidation] output_language` fixes the natural language of generated
  memory prose — session summaries, cross-session lessons, dream merges, and
  auto-improvement proposals — regardless of the input's language (for example
  `output_language = "English"`). Unset by default, so prose keeps following the
  dominant language of the input. Evidence quotes, code, identifiers, file paths,
  and raw session history always stay verbatim in their original language.
  (#2185)
- `[profile] harvest_prompts = "interactive"` keeps an orchestrator's generated
  session briefs out of the cross-project profile. A launcher sets
  `AI_MEMORY_SESSION_ORIGIN=automation` in the harness environment; the hook
  clients forward it, the server stamps a new `sessions.origin` column
  (migration V108), and the profile harvester skips `user-prompt` observations
  from those sessions. Capture, handoff and recall are unchanged, and the
  automated sessions' curated pages and stack signals still contribute. The
  default, `all`, harvests every session's prompts exactly as before (#2180).
- `ai-memory call <tool> [json-arguments]` is a shell path to every MCP
  tool for agents that cannot or should not load MCP (`memory_query`,
  `memory_briefing`, `memory_patch_page`, `memory_handoff_begin`, and the rest).
  It posts the call to the configured server's `/mcp` endpoint the way the
  other thin-client commands reach the server and prints the tool's text
  result. With no tool name it lists the server's tools and their input
  schemas. A call that names no `workspace`, `project`, `project_id` or
  `global` gets the current directory's project filled in, by the same rule as
  the session-less `mcp-bridge` (#1979). It exits non-zero on a tool error or
  a JSON-RPC error, and 2 on arguments that are not one JSON object (#2182).
- Added first-party Tencent WorkBuddy support. `workbuddy` (alias
  `work-buddy`) is an `AgentKind` (migration V107), so hook events are
  attributed to it and a Claude Code-shaped tool payload (`tool_name`,
  `tool_input`, `tool_response`) is stored as a closed tool observation
  instead of an empty `other` capture. `install-hooks --agent workbuddy`
  merges native `ai-memory hook --event … --agent workbuddy` commands for six
  events (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`,
  `PreCompact`, `Stop`) into the `hooks` key of `~/.workbuddy/settings.json`,
  keeps sibling settings and your own hooks, and changes nothing on a re-run.
  There is no script bundle. WorkBuddy fires no `SessionEnd`, so a finished
  session closes with `ai-memory finalize-session --agent workbuddy`.
  `install-mcp --client workbuddy` writes Claude Code's HTTP entry
  (`type: "http"`, `url`, optional `headers`) under `mcpServers` in
  `~/.workbuddy/mcp.json` (a token-file install gets the session-less stdio
  bridge); WorkBuddy only activates the new server after you trust it in its
  custom connector settings (自定义连接器), so approve `ai-memory` there after
  the install. `install-skills --agent workbuddy` writes the managed skills to
  `~/.workbuddy/skills` (global) or `.workbuddy/skills` (project). `setup`
  wires WorkBuddy when `~/.workbuddy` exists, `setup-agent --agent workbuddy`
  prints the hook block, and `uninstall` removes the entries. Transcript
  backfill and managed workstreams are not part of this change (#2184).
- The generated OpenCode plugins (V1 and V2) now capture a server-routed
  repository (`server = "<profile>"`, #992) through the native hook instead of
  dropping it. Its tool, prompt and lifecycle events, and its session-start
  handoff, reach only the profile's server, authenticated with the profile's
  own token; a new `ai-memory hook --expected-profile <name>` guard re-resolves
  the route from the directory and emits nothing unless it is exactly that
  profile, so a divergent walk or a missing binary drops rather than falling
  back to the install default. A repository without a `server` key keeps its
  existing direct capture. The native binary's path is now baked into both
  OpenCode plugins regardless of assistant capture (#2122).
- `ai-memory run --workstream NAME --or-new` selects the named workstream when
  it exists and creates it, as `--new NAME` would, when the server reports it
  does not — instead of failing with a 404 or a 409. The run line names the
  branch taken (`selected existing workstream NAME` / `created workstream
  NAME`). `--or-new` requires `--workstream` and conflicts with `--new`; if a
  racing caller creates the name first, it is selected rather than duplicated
  (#2045).
- `[routing] brief_on_project_change` (default `false`) re-briefs the agent when
  a session moves mid-session into another project. When a Claude Code prompt's
  cwd resolves through a `.ai-memory.toml` marker to a project other than the
  one the session started in, and that project has not been briefed in this
  session yet, its core brief (pinned, `_rules/`, `_slots/`, within the brief
  budget) is returned as additional context — once per project per session. A
  bare cwd with no marker never triggers it; the server owns the opt-in, the
  differs-from-session test and the once-per-session record, and a Cursor
  payload (which runs the same hook settings) is excluded (#2103).
- `[maintenance] lint_llm_interval_secs` (default `0`, off) runs the LLM
  contradiction pass across every project on its own persisted cadence, with
  one `lint` provider call per project that has enough semantic pages. With no
  provider it is skipped with one warning. While it is on, the daily rule-based
  lint keeps the last LLM findings in `_lint/report.md`, and the two scheduled
  jobs never run at the same time. `memory_briefing` and the `/api/v1` briefing
  now carry `lint`, the warning and finding counts of the project's latest
  report, and a session start in a project whose report lists warnings gets one
  count-only line pointing at it (#2021).
- `pi_tool_exposure` (`AI_MEMORY_PI_TOOL_EXPOSURE`) chooses how the generated
  Pi extension registers ai-memory's MCP tools. `direct`, the default, keeps
  today's behavior. `codemode` registers each tool with Pi's
  `exposure: "codemode"`, so Pi's codemode tool lists and calls them without
  their schemas being declared to the model. Preview, `--apply` and the
  `ai-memory upgrade` refresh all read the setting; tool names, session
  headers and lifecycle capture are unchanged (#1988).
- Added an opt-in, development-only Raw-RAG retrieval baseline to
  `ai-memory-eval`: overlapping source windows, local dense retrieval and
  cross-encoder reranking, with pinned models and per-window provenance.
  The shipped server, capture pipeline and retrieval defaults are unchanged (#2017).
- Added Pi session token totals from saved usage at agent stops and shutdown.
  Reloads, resumes and repeated reports preserve cumulative input, output and
  cache counts; missing usage stays unknown. Totals follow Pi's session history,
  including copied fork history. Per-response Pi ledger records remain
  unsupported; update the server and reinstall the Pi extension to enable
  session reporting (#1984, #1985).
- `llm_request_metadata_headers` (`AI_MEMORY_LLM_REQUEST_METADATA_HEADERS`),
  off by default, makes the `openai-compat` provider tell a gateway what each
  call is for: every chat attempt carries `x-ai-memory-workload`
  (`consolidation`, `profile`, `dream`, `lint`, ...), and
  `x-ai-memory-workspace`, `x-ai-memory-project` and `x-ai-memory-user` when
  the operation reads one scope or acts for one user, such as the session
  owner in consolidation or the operator of a private profile. A value that is
  not known as one name is left out, never guessed, and page content is never
  sent. Other providers never send these headers, and `AI_MEMORY_LLM_HEADERS`
  now refuses the four names for `openai-compat` at startup (#2001, #2004).
- Added `projects` and `headers` to `[[admission_webhooks]]`, so a bot can be
  woken straight from an observer webhook with no relay. `projects` limits a
  webhook to `workspace/project` entries; `headers` sends request headers whose
  values the server reads once from files at startup and never logs. A
  `message_send` webhook now also receives the message id, the addressed
  harness and the sending project (never the subject or body), on the MCP,
  admin, `/web` composer and `/web` edit paths, so the bot can pop exactly the
  message that woke it. Configs without the new keys behave as before (#2008, #2009).
- Showed the harness's session name beside its short ID in the agent dashboard.
  Codex reports names and renames at the end of a turn (#1948).
- Added Brazilian Portuguese translations of 24 product guides under
  `docs/pt-BR/`. The built-in documentation page serves them when the interface
  language is pt-BR, including the Markdown view and guide search, and falls back
  to English for guides without a translation (the changelog). The
  installation-state cards link to the matching translated section. The
  authenticated `/api/v1/docs` catalog keeps returning the English text (#2027).
- `assistant_excerpt_max_bytes` (`AI_MEMORY_ASSISTANT_EXCERPT_MAX_BYTES`) sets
  the byte cap on the assistant excerpt stored when `capture_assistant` is on.
  The default stays 2,000 and the value is clamped to 16 KiB. The client now
  sends up to 16 KiB of the scrubbed text and the server applies the cap, so
  a longer answer (about 600 CJK characters fit in 2,000 bytes) is no longer
  always cut in half. (#2118)
- `ai-memory message send`, `list`, `pop` and `cancel` now work with a normal
  API key on a multi-user server. They returned 403 because they called the
  root-only `/admin/messages*` routes. The new `/messages*` routes apply the same
  per-project grants as the `memory_message_*` MCP tools, and the CLI falls back
  to the `/admin` routes on an older server. Those routes stay root-only. Admin
  pop and cancel now also run the admission and observer webhooks, as the MCP
  tools already did. (#2146)
- Added `llm_quota_cooldown_secs` (default 900, env
  `AI_MEMORY_LLM_QUOTA_COOLDOWN_SECS`), how long a fallback chain (the default
  one or a workload's) skips a provider that reported it is out of credit or
  quota. The first call after that window tries the provider again, so a
  topped-up primary takes over again without a restart. `ai-memory status`
  names an exhausted primary and the fallback answering for it, and each
  candidate in the health payload carries a `circuit_reason`. (#2227)
- `ai-memory doctor` reports a data directory, or a parent of it, that other
  local accounts can write. Capture state and the root bearer live behind that
  directory: the hook spool's entries carry the token, so an account that can
  write the directory can replace the spool and read it out, and one that can
  write the parent can rename the directory away and put its own in place. The
  warning names the mode it found, and stays quiet for the owner-only default
  every install creates; a sticky parent is not reported, since it stops
  another account renaming an entry it does not own. Windows reports no mode
  here, since its access control lists are not what these bits describe. (#2352)

### Changed

- The built-in web interface and the management console now use the Memory
  Archive identity of aimemory.sh: its mineral-paper and graphite palette in
  both themes, Chakra Petch headings, IBM Plex Sans text and JetBrains Mono for
  code and identifiers, 2px squared controls, amber primary buttons and a
  copper focus outline. The sidebar, code blocks and the knowledge graph are
  dark technical panels in both themes, navigation icons are inline SVG line
  icons instead of Unicode symbols, and status chips, notices and section
  labels follow the site's badge, callout and kicker patterns. Templates read
  colors only from shared tokens (a test rejects stock Tailwind shades), the
  three new faces replace Instrument Sans, Bricolage Grotesque and Commit Mono,
  and the smallest text grows from 9-11px to 12-13px. Routes, markup
  structure, scripts and the theme choice are unchanged; the design system is
  documented in [`docs/ui-design-system.md`](docs/ui-design-system.md). (#2253)
- The interface-language picker in the top bar now follows the dashboard's
  control style instead of the browser's native grey select: the same border,
  radius, surface colors and height as the search box beside it, its own
  arrow, and the accent focus ring, in both the light and dark themes and on
  narrow screens. Switching language still works through the
  `ai_memory_language` cookie. (#2228)
- The auto-improvement reviewer now has explicit instructions for user
  corrections. When the user rejects, corrects, interrupts or undoes the
  agent's work and gives a reason, it proposes a `_rules/` page, or a patch to
  the one already on that topic, saying what to avoid, why and what to do
  instead, and quotes the user verbatim as evidence. An approach that failed
  for a technical reason goes to `gotchas/`. It recognizes a correction by
  meaning rather than by keywords, so the language does not matter, counts
  only `user-prompt` observations, and skips a refusal with no reason or a
  one-off rename. Proposals still follow the approval policy. (#1992)
- `install-hooks` and `setup` now write native POSIX hook commands with
  the binary and data dir as `"$HOME/..."` when they sit under your home,
  so a hook file kept in dotfiles works for other users and machines and a
  re-apply leaves it byte-identical. Pass `--absolute-paths`, or set
  `AI_MEMORY_HOOK_ABSOLUTE_PATHS=1`, to keep absolute paths. Hermes and
  Pool, which do not run hooks through a shell, keep absolute paths (#2035)
- Returned to the workstream picker after a harness launched by `ai-memory resume` exits, including on Ctrl+C.
- `/web/search` with no search term lists the ten most recently updated
  pages, from the selected project or from every project the viewer can read.
  It used to show only an empty prompt. (#2226)

- The cold-cluster dream pass prompt now resolves temporal state evolution
  and prioritizes explicit operator decisions, demoting superseded facts to
  history instead of retaining opposing statements as ambiguous conflicts. (#2297)

### Fixed

- `ai-memory uninstall` now sweeps WorkBuddy MCP config (`~/.workbuddy/mcp.json`)
  and skill directories (`.workbuddy/skills`, `~/.workbuddy/skills`) alongside
  the other supported clients. Previously `install-mcp --client workbuddy` and
  `install-skills --agent workbuddy` entries were left behind. (#2306)
- Pi assistant capture (`--capture-assistant`) no longer lets the native Stop
  overtake the turn's own prompt and tool events: `postPiStop` now drains the
  direct-hook queue before it spawns the native Stop, matching OpenCode 2. The
  ordering is online-only; an offline spool backlog is recovered on a separate
  drain, and that order is a documented boundary
  ([`docs/external-lifecycle.md`](docs/external-lifecycle.md)). (#2272)
- Pi assistant-response capture (`--agent pi --capture-assistant`) now
  forwards `--project-strategy` when spawning the native `stop` hook, matching
  the OpenCode integrations. Previously, `postPiStop` omitted
  `--project-strategy` even when `repo-root` was configured for all direct-HTTP
  events, splitting assistant stops into the current folder's project name in
  subdirectories or worktrees without `.ai-memory.toml`. (#2270)
- `move-project`, `merge-project`, and `move-session` now re-stamp
  `retrieval_history` rows to the target scope alongside other project and
  session records. They previously left those rows on the old scope, so
  `merge-project` cascade-deleted source retrieval history (and its
  `retrieval_history_hits`), while `move-project` and `move-session` hid
  moved session history from `/retrievals` and exposed it to cascade deletion
  when the source workspace or project was removed. (#2268)
- Corrected `docs/users.md` and `docs/security.md`, which still said every
  authenticated request sees the same pages and there is no project permission
  model. Per-project authorization (`#708`, slices 2–3) has shipped: a project
  can be `restricted` so only root, its creator, and explicitly granted users
  read or write it, while open projects stay open. Both docs now point to
  `docs/design-per-project-authz.md`. (#2343)
- CJK substring search now repairs a derived index row that an offline
  maintenance edit removed, even after the startup backfill watermark (#2337)
  has advanced past it. A direct SQL `UPDATE` of a page's or an observation's
  indexed columns fires the defensive `_au` trigger that deletes the row's CJK
  entry; the trigger now lowers that index's backfill watermark to the edited
  row, so the next open rebuilds it instead of resuming past the hole. An idle
  restart with no such edit keeps the O(1) resume. (#2344, follow-up to #2337)
- Preserved the beginning and ending of long native user prompts and opted-in
  assistant Stop excerpts, so trailing corrections and final results survive
  client capping. Full-input sanitization, existing byte limits and server
  opt-in checks are unchanged; an explicit marker identifies omitted middle text.
  ([#2342](https://github.com/akitaonrails/ai-memory/pull/2342))
- Preserved reported wiki writes and required full-tree walks after a confinement
  refusal. Once the entry is repaired, the next checkpoint includes the earlier
  writes even when another write was reported in the meantime, instead of waiting
  for the periodic sweep. (#2345, follow-up to #2337.)
- Applied the rendered-page `Cache-Control: private, no-store` policy to both
  wiki graph views (`/web/graph` and `/web/w/<workspace>/<project>/graph`).
  These viewer-dependent HTML responses had been omitted from that policy.
  (#2346, follow-up to #2328)

- A turn that ends without a normal `Stop` now leaves a turn end. Claude Code
  and Qwen Code fire `StopFailure` instead when an API error (a rate limit, an
  exhausted balance) ends the turn, Kimi Code fires `StopFailure` or
  `Interrupt`, and Codex fires `Interrupt` when the user interrupts it; none of
  them was wired, and a posted one was stored as an empty `other` row. They now
  run the stop hook and are stored as `stop failure: <error>` (with the error
  and its details) or `interrupt`. The rendered error text Claude Code and Qwen
  put in `last_assistant_message` is never captured as the assistant's reply.
  Re-run `install-hooks` (or `ai-memory upgrade`) to add the new entries.
  (#2303)
- OpenCode and OpenCode 2 incremental transcript exports no longer silently drop
  a visible record revision whose `time_updated` equals the saved cursor
  timestamp. Both native stores stamp `time_updated` with millisecond
  `Date.now()` rather than a unique revision number, so an in-place update kept
  the same `(time_updated, id)` pair and the strict-greater cursor predicate
  returned no event. The cursor now fingerprints every record in the newest
  millisecond bucket, re-emitting same-millisecond revisions and lower-id
  inserts without replaying unchanged records, preserving exact recovery
  intervals and single-snapshot reads, and still accepting the pair-only cursors
  earlier installs persisted. (#2338)
- The `ai-memory-wikisync` companion now shell-quotes the destination in the
  suggested `git add` and `git rm` hints, so a `--dest` containing spaces or an
  apostrophe is copied into a POSIX shell (`/bin/sh`, or Git Bash on Windows) as
  a single argument instead of splitting into multiple pathspecs or raising an
  unmatched-quote error. (#2314)
- `memory_patch_page` now keeps a CRLF page's line endings on the append-to-
  section, append-end-of-page and add-section paths, which previously injected
  lone `\n` boundaries into a CRLF page and left it with mixed line endings.
  The boundaries a patch inserts follow the page's dominant line ending, as the
  replace-section path already did. (#2290)
- Fixed OKF export links pointing at a different filename when a literal
  wikilink path contained an HTML character reference such as `&copy;`. (#2279)
- Fixed fragment-only links in wiki page bodies and footnotes navigating to
  the web root instead of the current page. Navigation now preserves the
  page path and query under default, custom-prefix, and root web mounts. (#2318)
- The `/web` namespace route decides whether a directory-shaped path has any
  pages with a scoped `LIMIT 1` probe instead of listing the project. Every
  unmatched path used to read every page row in the project before answering
  404, so a stale link, a mistyped URL or a fast series of probes cost a full
  table read each time. A real listing is unchanged. (#2327)
- When the OpenCode version probe times out, the `--version` command it tells
  you to run is now pasteable: the executable is quoted for the native shell
  (behind PowerShell's `&` call operator on Windows) instead of printed bare,
  so an npm install under a profile path with a space no longer splits. (#2336)
- The `finalize-session` command `ai-memory run` prints when it cannot
  finalize a hookless session now quotes the workspace and project for the
  native shell, as the `purge-project` and `move-project` confirmations do.
  It used POSIX quoting, so on Windows a scope name with an apostrophe
  (`'Levi'\''s work'`) did not paste into PowerShell. (#2334)
- When `ai-memory upgrade` installs the new binary but its hook refresh
  fails, the command it tells you to rerun is now the command that ran:
  it keeps `--config` when one was loaded, quotes each path for the native
  shell (behind PowerShell's `&` call operator on Windows), and drops the
  Windows `\\?\` prefix from the canonical binary and data-dir paths.
  Previously the hint lost `--config` and printed both paths unquoted, so a
  path with a space could not be pasted. (#2333)
- The `repair-split` and `merge-project` commands that `ai-memory run` prints
  for a resumed session held by another project now quote the workspace and
  the archive name for the native shell. Workspace names may contain spaces,
  and so may a folder-name project, which the archive name is built from; the
  pasted command used to split them into separate arguments. (#2332)
- The confirmation command that `ai-memory handoffs --expire-all` prints
  without `--confirm` now quotes the workspace and project for the native
  shell, as the `purge-project` and `move-project` confirmations already do.
  Workspace names may contain spaces, and the pasted command used to split
  them into separate arguments. (#2331)
- The wrapper's self-upgrade keeps the mode `ai-memory` was installed with.
  `mktemp` creates the staging file 0600 on GNU and BSD alike, and only
  `chmod +x` was applied before the rename, so a successful upgrade installed a
  0700 wrapper: the operator who ran it kept working while anyone else running
  that wrapper from a shared directory could no longer execute it. The staging
  file now takes the installed mode, falling back to 0755 when neither `stat`
  form is available. (#2330)
- A PowerShell hook that spooled an event while its server was unreachable
  recorded `auth_mode: "none"` even when the hook authenticates from
  `<data_dir>/auth-tokens/default`. On a default install, where no
  `AI_MEMORY_AUTH_TOKEN` is set, the drain then posted anonymously, the
  server answered 401, and the drain retired the entry as a terminal 4xx, so
  the events it held were lost without a diagnostic. The spool now resolves
  the same credential its own POST would have carried, which is what the
  shell bundle and the native spooler already do (#2134). (#2320)
- Pinned `restore-page` Git revisions before saving the pre-restore checkpoint.
  Restoring `HEAD` or `HEAD~1` with a dirty wiki no longer reads a different
  checkpoint after the safety backup advances HEAD. (#2317)
- Kept relay session-to-agent pins alive after the first delivery of events
  queued offline longer than 30 days. Delivery attempts now refresh the matching
  pin atomically without resetting the event's first-attempt retry deadline. (#2316)
- Corrected the wikisync top-level page allowlist example to include the `.md`
  suffix. The documented stem-only value matched no such page and could make
  `sync --check` report an omitted repository page as already in sync. (#2315)
- Preserved quoted full-text search phrases as contiguous, ordered terms
  instead of matching their words independently. Quoted CJK queries use the
  primary FTS stream so substring expansion cannot widen the phrase. (#2278)
- SessionStart now delivers the handoff snapshot captured by its claim
  transaction. A delayed turn checkpoint could previously refresh a quiet
  session's handoff during admission, leaving the updated row accepted while
  the receiving agent got the older checkpoint text. (#2340)
- `memory_patch_page` now separates an inserted section body from a heading
  at end of file even when the heading has no final newline. Previously,
  replacing such a section silently appended the body to the heading text.
  (#2311)
- Preserved the server's configured `auth.bearer_token_file` during uninstall
  when `AI_MEMORY_AUTH_TOKEN` overrides it for that command. Previously the
  credential cleanup deleted a root token under `auth-tokens/`, leaving the
  unchanged config unable to start the server without the override. (#2339)
- Preserved the configured root bearer during uninstall when
  `auth.bearer_token_file` names a file below a subdirectory of `auth-tokens`,
  or an absolute path that reaches it through a directory alias (on macOS,
  `/var/...` and `/private/var/...` are one file). The credential sweep now
  matches the kept file by same-file identity and walks the directory
  recursively, instead of comparing only top-level names and removing an
  enclosing subdirectory wholesale. (#2341)
- `ai-memory uninstall --only mcp`, `--only skills` and `--only instructions`
  no longer delete the hook credentials they leave behind. The server-profile
  token sweep ran unconditionally while the install-token sweep beside it was
  gated on whether the hooks were removed, so a partial uninstall kept the hook
  bundles but removed every token under `<data_dir>/auth-tokens/`, and capture
  started failing with 401 on the next session. Both sweeps now share one
  decision. (#2323)
- A page path that begins with one of the engine's own staging prefixes
  (`.ai-memory-tmp.` or `.ai-memory-delete.`) is refused at write time. The
  watcher skips those names and the checkpoint never stages them, so such a
  page was written and indexed while never reaching the markdown tree, which is
  the source of truth for it. The rule matches the file name the way the
  watcher does, so `.ai-memory-tmpX.md` and `my.ai-memory-tmp.md` stay ordinary
  pages, and existing rows remain readable. (#2329)
- Page paths that name the Windows console devices `CONIN$` and `CONOUT$` are
  now refused at write time, like the DOS port names they sit beside. Windows
  resolves both to a device even with an extension, so the write passed
  validation, opened the console handle, and failed partway through the atomic
  write with an OS error instead of a clean `InvalidPagePath`; a page created
  under such a name on Linux or macOS was then unusable from Windows.
  Follow-up to #462. (#2319)
- The auto-improve review prompt now shrinks its input-char budget by the same
  80% estimate margin that consolidation (#884) and bootstrap (#937) already
  apply, so a bundle the `bytes ÷ 4` estimate calls a fit stays inside the
  provider's `max_input_tokens` on denser (non-English prose, source code)
  corpora, which tokenize well above `÷4`. The per-session reviewer sized its
  budget with the flat estimate and no margin, the one path of the three that
  still could overflow on input alone. (#2309)
- Bounded complete per-session auto-improvement requests, including the system
  prompt, response schema and envelope reserve. Oversized recent-page context
  no longer crowds out
  observation evidence or bypasses the configured budget. An input budget
  too small for the complete request now records an `input_budget_too_small`
  skip without calling the provider; an explicit session ID can rerun the
  review after adjusting the budget. (#2313)
- The cross-session experience pass now honors `[auto_improve].max_input_tokens`
  when assembling summaries and optional wiki context. Its estimated request
  includes the system prompt, response schema and framing, with the same
  80% estimate headroom as bootstrap. A budget too small for the session
  context skips the provider call without advancing the scheduler cadence.
  Previously only per-item caps bounded the prompt. (#2312, #2309)
- Hot read paths do fewer disk reads, and the wiki backfill that rebuilds
  the CJK, entity and page-window indexes is now restart-safe: it records a
  per-pass watermark and persists wiki-file fingerprints, so a restart
  rescans only new or changed files instead of the whole tree. The
  missed-event reconcile sweep interval moved from 30s to 300s; live edits
  are still caught immediately by the file watcher. (#2337)
- Preserved separate installer and profile-apply backups when multiple updates
  happen in the same second, instead of overwriting the earlier recovery copy. (#2280)

### Security

- Updated the locked `libz-sys` to the patched `1.1.33`, clearing
  RUSTSEC-2026-0544 (a zlib heap buffer overflow in `gz_vacate()` reachable
  through `git2`'s vendored libgit2) from the dependency gate. The transitive
  `chrono` maintenance advisory RUSTSEC-2026-0543 (unmaintained, no patched
  release, pulled through the MCP SDK and `schemars`) is a documented policy
  exception in `deny.toml` and the CI audit until the SDK/schema dependencies
  drop it; no vulnerability is demonstrated. (#2347)
- Every `/web` page now sends `Cache-Control: private, no-store`, the promise
  `/api/v1` already made. Six handlers set it while the page-rendering
  handlers did not, so the project page, a page body, its history, the session
  timeline, search results and the inbox could be replayed from a shared
  browser profile's cache or bfcache after the viewer had signed out. Static
  assets are the deliberate exception: they carry no identity and keep their
  own caching. (#2328)
- The post-login redirect target rejects control characters. A URL parser
  removes ASCII tab and newline characters before it reads the scheme, so
  `?next=/%09/evil.example` reached the browser as `//evil.example` and sent
  an operator off-site straight after a successful local login. Deployments
  that mount the wiki at the host root were affected; the default `/web`
  slug already refused the payload. (#2321)
- A flag-based `ai-jail` launch forwards only the provider credentials the
  launched harness reads, which is what the ai-jail wrapper contract already
  did. On an ai-jail older than 3.0.1, or for a harness ai-jail has no preset
  for, `ai-memory run --jail` handed the sandbox every provider key set in the
  operator's environment, so a Codex session could read `ANTHROPIC_API_KEY`
  and the other providers' tokens. An automatically chosen harness still
  forwards what is set, because it is only resolved after the re-exec. (#2322)
- The event relay warns when it would send `AI_MEMORY_AUTH_TOKEN` over plain
  `http` to a host other than loopback. The token is the root bearer, and the
  relay attached it to every batch without looking at the scheme, so an `http`
  destination on a LAN or the internet published it to anything on the path.
  Loopback `http` and every `https` destination stay quiet, and the deployment
  is not refused; the warning names the destination so the operator can decide. (#2324)
- A native transcript read refuses anything that is not a regular file, so a
  symlink planted at the session file it was about to open is no longer
  followed. The lookup validated the path and then reopened it by name, which
  left a window for the file to be swapped between the two, and a FIFO put
  there could stall the read. The open now uses `O_NOFOLLOW` with a descriptor
  comparison, the way the Antigravity transcript reader already did; a
  transcript reached through a symlinked home still reads. (#2351)

## [3.4.7] - 2026-11-15

### Fixed

- A `move-project` true move now re-resolves project-only cross-project links
  (`[[project:path]]` with the workspace omitted) in the source and destination
  workspaces, so the moved project's edges rebind to the destination workspace
  and the live graph matches a clean reindex of the unchanged Markdown.
  Previously the restamp left those edges pointing at the old workspace's
  target. Explicit workspace-qualified and bare same-project edges are
  unaffected. (#2264)

- Cross-project message `evidence` within the 1 000-character MCP/admin budget
  is no longer silently truncated at the store boundary, and the
  `memory_message_send` truncation notice on longer inputs is preserved. The
  store evidence cap was left at 1 000 bytes after #2241, cutting multibyte
  strings and `[message evidence truncated; ...]` suffixes short; it is now
  4 KiB. (#2283)

- `ai-memory uninstall` now sweeps Hermes skill directories (`.hermes/skills`,
  `~/.hermes/skills`, `$HERMES_HOME/skills`, and the Windows `%LOCALAPPDATA%`
  default) alongside the other supported Agent Skill roots. Previously none of
  the Hermes skill roots were scanned, leaving managed skills behind on
  uninstall. (#2285)

- The TypeScript SDK's `pages.update` preserves profile entry stack filters
  and enforcement metadata when editing the body. (#2207)

- Fixed XLSX document import rejecting the Open XML SDK's unnumbered
  `xl/worksheets/sheet.xml` worksheet part. (#2208)

- `move-session` with `--pages move` now migrates `page_feedback`,
  `query_page_signals`, and `entity_page_links` (along with matching target
  `entities`) alongside the moved `sessions/<id>.md` page versions, and
  `open_feedback_findings` verifies page scope on join. Previously, feedback
  on a moved session page stayed scoped to the source project, continuing to
  appear in source lint findings while missing in target and getting removed
  if the source project was purged; query signals and entity links similarly
  stayed on the source scope. `PagesMode::Regenerate` continues to leave
  retired `is_latest = 0` versions' historical rows in source. (#2254)
- The SessionEnd consolidation worker no longer replaces a session page the
  agent writes with `memory_write_page` while the worker's completion is
  running. It checked for the agent's page once, before the completion, and
  then wrote unconditionally, so the agent's page survived only as a
  superseded version. The worker now writes conditional on the page version it
  read before that check and keeps the agent's page when it lands in between;
  a rule-based summary or checkpoint landing in between is still replaced, as
  before. (#2275)
- A Claude Code subagent's compaction is no longer treated as the session's.
  Since Claude Code 2.1.323 a subagent's `PreCompact` and post-compaction
  `SessionStart` carry its `agent_id` under the parent's session id, and
  ai-memory injected the session's post-compaction anchor into the subagent
  (the parent's prompts as the source of truth for its task), rewrote
  `sessions/<id>.md` as a checkpoint, and let the recap start at the
  subagent's compaction. A compaction that names an `agent_id` now gets no
  anchor and no checkpoint and is stored as a `subagent pre-compact` event;
  the session's own compaction is unchanged. (#2301)
- Zero-LLM session pages now get the duplicate-title collision backstop the
  LLM consolidation and `memory_write_page` paths already apply (#926): when a
  rule-based `sessions/<id>.md` write (SessionEnd, the compaction checkpoint,
  or the idle-end tick) takes a title that already names another of the
  project's latest pages, it suffixes the session short id. A resume habit that
  opens every session with the same phrase ("where were we?") no longer gives
  every page one title and trips ai-memory's own `duplicate_title` curator
  finding. (#2300)
- Devin POSIX shell (`hooks/_lib.sh`, `hooks/devin/*.sh`) and PowerShell
  (`hooks/lib/ai-memory-hook.ps1`) hooks now match native `ai-memory hook`
  behavior (#2237) for `AI_MEMORY_SESSION_ID`: whitespace-only values are
  ignored, top-level native payload session IDs take precedence over both
  `AI_MEMORY_SESSION_ID` and `<data-dir>/hook-state/devin-session-id` (and are
  forwarded on PowerShell handoff requests when missing), and a pinned bare
  `session-end` keeps the fallback `devin-session-id` slot intact. (#2256)
- `export-okf` no longer silently drops a concept page that occupies an
  OKF-reserved filename (`index.md` or `log.md`) at any depth, such as a
  hand-authored `notes/index.md`. OKF v0.2 §3.1 reserves both names
  throughout the hierarchy, so the export now refuses with the page's path
  and asks you to rename it, instead of returning a `200` bundle that is
  missing the page. A frontmatter-less file at a reserved name (the raw event
  ledger) is still skipped. (#2233)
- `memory_patch_page` `replace_section` now keeps the blank line after a
  section's heading and before the next heading, instead of collapsing
  `## H\n\nbody\n\n` into `## H\nbody\n`. A `content` that repeats the
  section's own heading is refused (`section_content_repeats_heading`) rather
  than written, which used to leave two identical headings that no later edit
  could target. (#2239)
- `memory_patch_page` now preserves blank-line padding around nonempty section
  bodies in CRLF Markdown and avoids adding an LF-only boundary. Previously,
  the padding was lost when the section was replaced. (#2281)
- Fixed project activity timestamps and default ordering ignoring newer
  sessions or page updates whenever an older observation existed. Project
  lists now use the latest of all three activity sources. (#2266)
- Retrieval benchmarks no longer inherit unreported `AI_MEMORY_*` settings
  from the evaluator's environment. Pass server settings explicitly with
  `--server-env` or `--candidate-server-env` so the report records them. (#2282)
- The document importer now preserves DOCX nonbreaking hyphens encoded as
  `w:noBreakHyphen` elements. It previously dropped them and joined the
  surrounding text, turning `Profit‑loss` into `Profitloss`. (#2234)
- The lifecycle relay now accepts an identical concurrent `init` whose peer
  created the queue directory first, after rechecking its privacy and path
  guards. It previously failed with `File exists` during first-time startup.
  (#2265)
- `status --json` now preserves the server's write-queue depth and wiki-format
  diagnostics. Both fields were read from the server and shown in the human
  report but silently dropped from JSON, hiding a backed-up writer from
  monitors. Older servers that omit the fields keep the same JSON shape. (#2235)
- Kept explicit page titles in the final Markdown frontmatter for single and
  batch writes, preserving their existing precedence over webhook mutations.
  Reindexing no longer replaces the selected title or creates an extra version
  solely because the file carried a different title. (#2250)
- The document importer now excludes DOCX moved-source revisions
  (`w:moveFrom`) while retaining the destination text (`w:moveTo`). It
  previously extracted both copies of a tracked move, duplicating text that
  appears only once in the accepted document. (#2236)
- Rejected Copilot Chat Completions structured output stopped at its token
  budget before parsing it as JSON. A valid-looking partial object could
  previously be accepted as a complete result; it now reports the terminal
  `truncated-response` error, matching Copilot Responses. (#2251)
- The document importer now resolves XLSX worksheet and PPTX slide
  relationships by XML namespace rather than requiring the `r:` prefix.
  Valid files using a different prefix no longer fail to import. (#2273)
- Fixed native Devin and ZCode hooks ignoring `AI_MEMORY_SESSION_ID` on events
  without a native session id. Explicitly pinned executions now keep their own
  capture identity instead of sharing the fallback session. A pinned Devin
  session end leaves the unrelated fallback slot intact. (#2237)
- Fixed wikisync exports silently omitting pages beyond a legacy server's
  100-page `recent` limit. The fallback now fetches the full `pages` listing
  before planning any file changes. (#2252)
- OKF exports now include ordinary concept pages beneath nested `_pending`
  directories such as `notes/_pending/manual.md`. The exclusion for the
  project's proposal staging directory matched that name at every depth and
  silently omitted these pages. Project-root proposal sidecars stay excluded. (#2238)
- Fixed **Restart Server** in the macOS menu app retaining the previous data
  directory after its override was added, changed, or cleared in Settings.
  Restart now reloads changed launch arguments and the data-directory override
  even when the bundled executable's path is unchanged. An invalid bundled
  template leaves the installed job alone; a failed reload restores its
  previous plist so a retry still reloads the selected configuration. (#2267)
- Updated the root, importer and relay lockfiles to `quinn-udp` 0.5.16,
  resolving RUSTSEC-2026-0538 in dependency audits, and the relay lockfile
  to `quinn-proto` 0.11.19 for RUSTSEC-2026-0523 and RUSTSEC-2026-0524. (#2242)
- A cross-project message whose body is within the published 8 000-character
  budget is no longer silently truncated at the store boundary. The store
  field cap reused the 16 KiB handoff budget, so a body of mostly multibyte
  characters was cut mid-text even though the MCP and web callers had accepted
  it; messages now have their own 32 KiB cap, which holds 8 000 characters at
  UTF-8's four-byte worst case. (#2241)
- Fixed Crush transcript imports skipping messages written during an import by
  reading their events and incremental cursor from one SQLite snapshot.
  Baseline cursor timestamps and revision fingerprints also share one snapshot. (#2243)
- Fixed MCP and HTTP/admin message pop and cancel treating an explicitly blank
  `message_id` as omitted, which could claim the oldest message or cancel the
  whole outbox. Blank ids are now refused without changing pending mail;
  omitted ids and valid UUIDs with surrounding whitespace keep their behavior. (#2244)
- Fixed CLI/admin message sends counting the body, subject and evidence caps
  in UTF-8 bytes instead of Unicode characters after scrubbing. Multibyte text
  within both the character budgets and the existing store byte limits is now
  preserved. ASCII truncation and the final store byte limits are unchanged. (#2245)

- Codex transcript imports resumed from a saved cursor now label each new
  event with the working directory of its turn. Codex writes a `turn_context`
  record only when the turn context changes, and an incremental export read
  only the records after the cursor, so events before the next `turn_context`
  had no record cwd and the capture policy judged them from the session cwd
  instead. The export now takes the last cwd from the records before the
  cursor, as a full export does. (#2258)
- OpenCode transcript imports now keep each tool call's `callID` on the call
  and its result. The adapter dropped the id, so each result took the
  strictest capture decision among all calls of its turn, and one excluded
  call withheld the results of every other call in that turn. A result is
  now paired with its own call by id. (#2259)
- A page under an uppercase folder such as `_RULES/` or `Decisions/` no
  longer gets the rule or decision kind. The path-kind match used SQLite
  `LIKE`, which ignores ASCII case, so `_RULES/x.md` carried rule authority in
  search while the rule and briefing loaders, which match `_rules/` exactly,
  never loaded it. The match is now case-sensitive and such pages are facts. (#2260)
- A page tagged `do-not-answer-from`, `test-fixture`, `superseded` or
  `historical` now stays at or below its authority cap in every search. The
  cap was applied once to the base factor, then session-recall routing and the
  opt-in belief, feedback and query-signal adjustments were added after it, so
  a tagged session page could reach 1.03 under the default session-recall bonus
  and a tagged page with query signals could outrank untagged pages. The cap is
  now applied after each of those adjustments; untagged pages rank as before. (#2261)
- The profile harvester no longer skips user prompts or curated pages that
  share a timestamp with the last row of a full 2 000-row pass, which happens
  with imported prompts that keep their original `occurred_at`. The pass cut
  the group at the row limit and moved its mark to that timestamp, so the
  rest of the group was never read. A pass now returns the whole group. (#2262)
- `auto-improve-report` no longer drops the eval-gate rejection finding when
  `--top-limit` is small. The finding summed `eval_gate_*` reasons from the
  rejection-reason table, which keeps only the top N reasons, so with
  `--top-limit 1` three human rejections hid two eval-gate failures. The
  report now reads a separate eval-gate count that ignores the limit. (#2263)
- `ai-memory-eval retrieval` no longer prints credential `--server-env` and
  `--candidate-server-env` values in its reports. The run's config line,
  which lands in `report.md`, `report.json` and the log, copied every
  `KEY=VALUE` pair as given, so a reranker provider key passed the way the
  evals README describes ended up in a report meant for `docs/benchmarks/`.
  A variable whose name has a `KEY`, `APIKEY`, `TOKEN`, `SECRET`,
  `PASSWORD`, `PASSWD`, `CREDENTIALS` or `HEADERS` word now shows as
  `env:NAME=<redacted>`; the eval server still receives the real value.
  Values the line keeps, and `--query-arg` values, also pass through the
  built-in sanitizer, so a password inside a URL or a provider key under an
  unrelated name is redacted too. (#2274)
- `memory_handoff_accept` no longer claims the latest eligible handoff when
  `handoff_id` is explicitly empty or whitespace-only, and `memory_write_page`
  and `memory_delete_page` no longer drop a blank `expected_page_id` and write
  or delete unconditionally. A blank id in either place is now refused with
  invalid params and changes nothing, as message ids already are (#2244).
  Leaving the argument out keeps the latest-handoff and unconditional
  defaults, and a valid id with surrounding whitespace still selects its
  row. (#2298)

### Security

- The eval QA grader no longer reuses the answerer's API key, key-env, or
  auth file when it is pointed at a different provider or base URL. A grader
  at a different endpoint must supply its own credential (or the run skips),
  so an answerer key is never sent to an endpoint it was not issued for.
  (GHSA-5xw9-4g32-84fr)
- The macOS menu bar app no longer keeps sending a retained bearer after a
  failed credential update. When a keychain save failed while the user was
  pointing the app at a new server, the old token stayed in the keychain
  while the binding had already moved to the new server, so it was sent there
  and re-adopted on the next launch. A failed save now clears both the stored
  token and its binding, and the failure is surfaced in Settings. A rarer
  double fault, where that follow-up clear also fails and leaves the old token
  in the keychain, is now recorded so the next launch keeps it unbound (and
  unsent) instead of re-adopting it to the current server.
  (GHSA-xj78-fp6w-8r74, #2289)

## [3.4.6] - 2026-11-13

### Fixed

- The dashboard's envelope icon (sidebar Inbox link, inbox rows and empty
  state, and the Open inbox / Message agent buttons) now renders at the
  size and baseline of the surrounding text on macOS. #2003 left `✉`
  (U+2709) to the platform, expecting Apple Color Emoji, but CoreText
  resolves it to Menlo, whose glyph sits small and low. The templates now
  draw it as an inline SVG that inherits the text colour, and the three
  translated button labels no longer carry the glyph. (#2230)
- `backup --to` and `export-okf --to` now decode the downloaded archive to its
  end before replacing the destination, so a complete `200` whose gzip body has
  a corrupt CRC or a missing trailer is refused and the existing archive is
  kept, instead of being overwritten with bytes `restore` then rejects. The
  earlier check read only the gzip signature. (#2206)
- `install-mcp` on Windows no longer writes the `\\?\` verbatim prefix into
  a bridge entry's `--data-dir`. Hermes rewrote it into `C:\?\C:\...` and the
  bridge failed to start; the entry now carries the plain drive path, as
  `setup` and the generated hooks do. (#2203)
- The `/health` page no longer reports a database it could not measure as an
  empty one. When the storage pragma reads failed, the database row rendered
  `0 bytes, 0 reclaimable` — indistinguishable from a real measurement of an
  empty store — and the reclaim advice was suppressed as if there were
  nothing to compact. The figures now read `unknown` and a check reports that
  they could not be read. A failed read still never takes the page down.
  (#2215)
- Fixed the web inbox refusing to load when a project name was also another
  project's legacy key. The default mailbox now opens through the project id.
  A request that names the clashing project keeps the page and shows a warning
  pointing to `merge-project`, where it used to return a bare 400. (#2224)
- Fixed Gemini structured replies stopped at `MAX_TOKENS` being accepted or
  reported as unrelated JSON errors. They now report truncation before parsing,
  allowing profile classification to split the batch and recover its verdicts. (#2218)
- The root-only `/pending` triage page now sends `Cache-Control: no-store`,
  like `/health` and `/workstreams`. It sent no `Cache-Control` at all, so a
  cached copy could list a proposal an operator had already approved or
  rejected as still pending, with its no-longer-actionable review id and CLI
  commands, until the page was force-reloaded. (#2225)
- `adopt-project-identity` now drops the hook router's cached resolution for
  the project that gave the identity away, so the checkout's hooks reach the
  project that took it. That cache keys entries on the repository identity, and
  the move left the pre-adoption entry in place: until the server restarted or
  the entry aged out, new sessions, prompts and observations kept landing in
  the project the command had just emptied and archived. (#2216)
- `POST /admin/rename-project` now invalidates the hook router's scope cache
  for the renamed project, as `rename-workspace` already did for a renamed
  workspace. A repository whose `.ai-memory.toml` declares `project = "<old
  name>"` routes by that name, so after a rename its warm cache slot kept
  sending captures into the renamed project while a freshly started server
  re-resolved the same marker and created an empty project under the old name
  — which of the two a capture landed in depended on whether the cache
  happened to be warm. Other projects' cached slots are left untouched.
  (#2221)
- `ai-memory run claude --resume <name>` now links the session Claude resumed
  and imports its transcript. The session name was recorded as the native
  session id, so the transcript was never found: the run exited 0 with the
  conversation missing from the workstream ledger, the server refused that
  session's hook events, and the next run in the workstream started a fresh
  session. A transcript path passed to `--resume` was recorded the same way;
  its session id is now linked correctly, though a transcript outside
  `~/.claude/projects` is still not imported. A `--resume <uuid>` is
  unchanged. (#2200)
- Fixed `drop_subagent_captures` dropping the rest of a Codex, Qwen Code, Kimi
  Code or CodeBuddy main session after its first subagent event. These
  harnesses report a subagent under the parent's `session_id`, so, as for
  Claude Code, only the subagent's own events are dropped now, and the main
  session keeps its prompts, tool calls, Stop, SessionEnd, summary and
  handoff. A Cline event counts as a subagent's only when it carries a
  `parent_agent_id`, so an opted-in Cline project no longer stores nothing.
  (#2195)
- Fixed Gemini CLI sessions never storing a user prompt or a turn end.
  `install-hooks --agent gemini-cli` now wires Gemini's `BeforeAgent` to the
  prompt hook and `AfterAgent` to the stop hook. Gemini appends the contents
  of every `@`-referenced file to the prompt it hands both hooks; they are cut
  in the native hook before it spools and on the server, and the model's
  reply (`prompt_response`) is stripped like other assistant messages. The
  shell and PowerShell script hooks, which cannot cut them, drop a prompt
  carrying file contents and a turn end carrying the reply. Re-run
  `ai-memory install-hooks --agent gemini-cli --apply` on an existing
  install. (#2196)
- The profile pass no longer drops a whole classification batch to the
  zero-LLM detector when the model's answer is cut at the output budget. A
  truncated batch is now halved and the halves classified again, within the
  pass's cap on classification calls, so verbose models and long sentences
  still get LLM verdicts. A single sentence that still truncates falls back as
  before. (#2199)
- The OpenAI-compatible providers now treat `finish_reason = "max_tokens"` as
  truncation, the Anthropic stop reason that some gateways in front of Claude
  pass through unchanged. A structured answer cut there now reports a
  truncated response instead of a misleading parse or schema error. (#2199)
- Fixed OpenCode Responses structured replies stopped at `max_output_tokens`
  being accepted or reported as JSON or empty-content errors. They now report
  truncation so profile classification can split the batch and recover. (#2219)
- A managed session start that cannot be bound to a single eligible run — two
  live managed runs in the same checkout with a stale shared-daemon run id
  matching neither — no longer falls through to the legacy project-wide handoff
  path and accepts an unrelated task's handoff. Such a start is now refused with
  a `403` the native hook reports on stderr, leaving every handoff open for an
  explicit `memory_handoff_accept`; a plain session start, a stale id that
  matches no run, and a safely bound managed start are all unaffected. Follow-up
  to #987. (#2194)
- `ai-memory checkpoints` and `ai-memory commit` now use the wiki of the server
  the checkout routes to, matching their paired command `restore-page`. From a
  checkout whose `.ai-memory.toml` selects a server profile, `checkpoints`
  listed the install-default server's history and `commit` wrote its checkpoint
  there, so an OID from either could not be restored on the profile server
  `restore-page` targets. An explicit `AI_MEMORY_SERVER_URL` still uses the
  install-default wiki, and a marker that selects an unresolvable profile now
  fails closed rather than acting on another server's wiki. (#2186)
- Fixed a profile-routed checkout failing closed on Windows when its server
  profile's root was registered as a verbatim path (`\\?\C:\...`, the spelling
  `fs::canonicalize` and some harnesses produce). The root was read as a UNC
  path and matched no checkout, so `checkpoints` and `commit` refused rather
  than reaching the profile server. Verbatim and plain spellings of a path now
  compare equal. (#2186)
- Fixed page deletion moving a directory out of the wiki. Child pages stay
  accessible even when the directory replaced an indexed page. (#2190)
- Kept usage calls from an oversized native tool result available for the next
  hook by preserving the transcript cursor on a spool size refusal. (#2179)
- Restored TypeScript SDK page reads and updates on supported servers that
  predate the section metadata added in 3.3.0 (#2136).
- The TypeScript SDK's `pages.update` loads the complete body before applying
  a change. It refuses an incomplete body when the read cap prevents this,
  so a metadata-only edit cannot replace page text with a truncated preview (#2054).
- Fixed `ai-memory-wikisync sync --propagate-deletes` deleting a newer server
  page after a repository deletion when only unexported metadata had changed.
  A newer version now requires the usual conflict resolution (#2055).
- Fixed the scheduled backup example skipping the online snapshot after a
  failed mirror push, and skipping retries when the files were unchanged (#2135).
- Preserved the longer LLM fallback cooldown across overlapping provider
  failures, honoring the provider's retry hint when another in-flight call
  reports a shorter wait. (#2187)
- Fixed conditional page reads from configured cross-origin frontends by
  exposing `ETag` and allowing `If-None-Match` on `/api/v1`. (#2175)
- The TypeScript SDK's `api.page` reads stored paths with literal percent
  escapes such as `notes/%2e/example.md`. (#2217)
- `backup` and `export-okf` now preserve the previous archive when a server
  returns a successful response without a gzip signature, such as an HTML login
  page or an empty response (#2138).
- Fixed `profile show` and `profile forget` choosing a `.md` sibling over an
  existing exact path. `profile forget` also reports a missing entry when
  connected to an older server. (#2188)
- A hook event larger than the 10 MiB spool-entry cap (typically a base64
  image in a `PostToolUse` `tool_response`) is no longer spooled whole. Such an
  entry could be written but never read back, so it sat in `hook-spool/`
  undeliverable forever — never sent, never charged an attempt, never aged out
  — while `ai-memory doctor` kept counting it as waiting. It is now dropped as
  one undelivered event at capture time, and an over-cap entry an older binary
  already spooled is dropped (and counted) on the next drain instead of wedging
  the queue. (#2179)
- `ai-memory profile show` and `ai-memory profile forget` now accept an entry
  the way `profile list` and the digest name it — with or without the `.md`
  suffix — so `profile forget workflow/never-push` removes the entry instead
  of targeting a non-existent `.md`-less sibling. `forget` also fails with a
  non-zero exit when the entry was not there, because `/admin/delete-page`
  reports whether it removed an entry, including Markdown the watcher has
  not indexed yet. The `memory_delete_page` tool still acknowledges an
  already-absent page with `deleted: true`. (#2181)
- Fixed native install and reinstall with a trailing slash in
  `AI_MEMORY_LIB_DIR`. (#2171)
- Preserved the installed Claude Code native hook URL and stored credentials
  during `ai-memory upgrade` when no server URL is configured. (#2210)
- Fixed conditional page reads returning a full response for a matching weak
  ETag, a list of validators or the `If-None-Match: *` wildcard. (#2173)
- Fixed the container wrapper reporting success after a native host-client
  extraction or install failure. The wrapper keeps the previous cached
  archive and retries on the next host command that checks for updates. (#2174)
- Fixed Windows hook workers inheriting the hook executor's output pipes.
  Background uploads and startup backfills now inherit only their own standard
  streams, so waiting for hook output no longer waits for a worker's HTTP
  request. (#2193)
- `ai-memory doctor` now finds a Windows Hermes install, and
  `install-skills --scope global --agent hermes` writes where Hermes reads
  skills. Hermes' Windows setup keeps its home at `%LOCALAPPDATA%\hermes` and
  exports `HERMES_HOME` only into its own process tree, while ai-memory looked
  at `~/.hermes` alone. `doctor` therefore printed no Hermes profile even with
  a configured `config.yaml` (its JSON `hermes` array stayed empty), and the
  global skills went to a directory Hermes never reads. One resolver now
  follows Hermes (`$HERMES_HOME`, else the platform default with
  `$HERMES_DATA_DIR_SUFFIX` appended) for the doctor scan, the community
  plugin check, a named profile's marker routing and the skill root, and the
  `install-hooks` and `setup-agent` guidance names the platform path. (#2211)
- `ai-memory status`, `GET /admin/status` and the `/health` panel no longer
  count or list a failed session consolidation that a newer consolidation of
  the same session has since completed. A session that ends, resumes and ends
  again queues a new generation; when the old one had given up and the new one
  succeeded, the old failure stayed in `failed` and `failed_sessions`, so the
  panel kept its warning and a #1692 watchdog re-ran sessions that were already
  consolidated (14 of 19 reported failures on one server). A failure newer than
  the session's last completed generation is still reported. (#2160)
- Fixed `merge-project` dropping the source project's repository identity.
  The git remote identity and its derived name keys sat on the project row the
  merge deletes. After merging the remote-named half of a split into the
  folder-named one, the direction `ai-memory run` prints for a split it cannot
  repair by renaming, nothing routed the checkout to the merged project: the
  next capture could open a new project under the remote's name, and
  `ai-memory run`, still bound to the deleted project, had no candidate to
  offer. The identity now moves to a target that carries none, and a target
  that already belongs to another repository keeps its own. (#2156)
- Fixed `merge-project` leaving this client's checkout link and saved project
  binding on the source project it removed. A checkout bound to the source
  kept sending the deleted project id, so `ai-memory run` and
  `ai-memory workstreams` got 404 from it until `--project-id` or the project
  picker replaced the binding. A confirmed merge now re-points both at the
  target, as `repair-split` does, and the merge report names both project
  ids, so a merge by project name is covered too. (#2158)
- Docker images now run the server under `tini`, which reaps orphaned helper
  processes rather than leaving zombies under the container's PID 1. It
  forwards shutdown signals to the server so graceful draining still works.
  (#2163)
- The `[retrieval] abstract_vectors` documentation now says the stream ranks
  only pages whose frontmatter carries an agent-written `abstract:`. Session
  consolidation, the dream pass and the forget sweep never add that line, so on
  a default install the stream has almost nothing to rank until an agent writes
  an abstract by hand. (#2161)
- The compaction recap now says "1 earlier prompt omitted to fit" when exactly
  one older prompt does not fit its budget, instead of "1 earlier prompts
  omitted". The anchor's own "1 prompt between these was omitted" line already
  used the singular. (#2166)
- `ai-memory uninstall` now keeps `~/.cursor/hooks.json` loadable by Cursor.
  It removed ai-memory's entries and wrote the hooks you keep back with plain
  `/`, so a hook with a URL such as `curl https://…` put a bare `//` in the
  file and Cursor dropped every hook in it without a message. Uninstall now
  writes the same `\/` escape that `install-hooks --agent cursor` writes.
  (#2165)
- `POST /admin/purge-session` (and `ai-memory purge-session --confirm`) for a
  session that is not in the named workspace/project now answers 404 before
  it does anything. It used to tell the `purge_session` admission webhook
  about the purge and commit a `pre-purge-session` checkpoint of the wiki
  first, and only then find that there was nothing to purge. (#2167)
- The lint's `stale` rule now follows `[decay.half_life_days] episodic` when
  it is set. The rule only flags episodic pages, but every lint path (the
  `memory_lint` tool, `POST /admin/lint` and the scheduled lint) derived its
  threshold from the scalar `[decay] lambda`, while the forget sweep scores
  those same pages on the episodic curve. With `episodic = 180` an unread
  session page was reported stale after about 30 days instead of about 156.
  (#2168)
- A native transcript export now records a loss when a message carries a
  pasted image or attached document (Claude `image` / `document` blocks, Pi
  `image` blocks, Codex `input_image` items). The text of the message was kept
  and the attachment was dropped with nothing in the export's losses, unlike
  images in tool results and every other excluded block type. (#2169)
- `POST /admin/move-session` (and `ai-memory move-session --confirm`) now
  refuses an open session, or one with a pending consolidation job, before it
  writes its `pre-move-session` wiki checkpoint. The 409 used to come back
  after that commit had already been added. (#2170)
- On Windows, the hook commands generated for agents whose runner is
  PowerShell (Codex, Grok, DSH, Copilot CLI, Gemini CLI) now single-quote the
  executable, `--data-dir`, server URL, token and project strategy. They were
  double-quoted, and PowerShell expands `$name` and backtick escapes inside
  double quotes, so an install path or data dir containing either (`$` is legal
  in Windows user and folder names) reached the hook rewritten: a `bin $HOME`
  folder became `bin C:\Users\<you>` and no hook ran. cmd.exe agents and
  Antigravity are unchanged, and existing entries are still recognized and
  replaced on re-apply. (#2176)
- `restore --with-config` (and a restore into a data dir with no
  `config.toml`) now checks that the backup's config, with the environment
  applied, supplies the `[auth].token_pepper` its API keys were hashed with,
  before anything live is replaced. It used to skip that check, report success,
  and leave a server that refused to start; the refusal now points at the
  original pepper instead of `--with-config`. (#2172)
- Fixed `restore` replacing live data and installing a backup's malformed
  `config.toml`, which prevented the restored server from starting. (#2209)

- Fixed `retrieval-compare` treating unmeasured cutoffs as zero, which could
  invent accuracy gains or losses and first-hit ranking moves between runs
  with different `--ks`. Incompatible or incomplete hit/recall grids are now
  refused before a comparison is printed. (#2220)

### Security

- `ai-memory uninstall --only hooks` now withdraws ZCode's capture hooks. ZCode
  stores its wiring under `hooks.events` in `~/.zcode/cli/config.json`, a shape
  the uninstall swept for no other agent, so it exited reporting that no
  ai-memory wiring was found while all six generated capture hooks stayed
  enabled. A user who trusted that result kept sending prompts and tool
  activity under a capture they had asked to remove. The uninstall now strips
  every ai-memory entry from that file while the user's own hooks, model and
  hook-level settings survive. (GHSA-qmg7-f7fg-rg4x)

## [3.4.5] - 2026-11-10

### Security

- On a server with authentication on, a browser app on an origin allowed with
  `--cors-allow-origin` can now call `/api/v1`. Authentication ran before the
  CORS layer, and a browser sends its CORS preflight without credentials, so
  every preflight got a 401 and the browser blocked the real request. The CORS layer now answers the preflight
  ahead of authentication, still only for `/api/v1` and the configured origins;
  every real request is authenticated as before, and its 401/403 now carries
  the CORS headers so the page can read it. (#2105)
- `ai-memory run` no longer stores the fragment of a credential cut at the
  128 KiB limit of a native transcript record. That cut ran before the
  sanitizer, so a key whose tail fell past the limit could be too short for
  any pattern to match and was kept verbatim; once an earlier secret in the
  record was redacted to a short marker, the fragment fit inside the later
  caps. The cut now drops a token it lands inside. Event ids are derived as
  before, so a resumed run replays its existing events. (#2107)
- Updated the MCP Rust SDK to 3.9.0 so the bridge limits non-streaming HTTP
  response bodies. (GHSA-c9f9-cp8h-jcj5) (#2140)
- Updated the bundled SQLite in `ai-memory`, `ai-memory-importer`, and
  `ai-memory-relay` to address RUSTSEC-2026-0459 (CVE-2026-119375). (#2140)
- Stopped the example backup script and its mirror `.gitignore` from syncing
  the data dir's bearer tokens (`auth-tokens/`, `auth-token`, `auth-header`,
  all plaintext mode 0600) and the pre-delivery hook spool (`hook-spool/`) to a
  pushed git mirror. The generic secret globs matched none of them, so a user
  following `docs/backup.md` leaked their root token to the remote. Both now
  exclude every one, and `docs/backup.md` documents them. (GHSA-w35v)

### Fixed

- Claude Code machine turns that reach the prompt channel — an agent-team
  `<teammate-message …>`, a `<cross-session-message …>`, a `<task-notification>`,
  the "Another Claude session sent a message" envelope, and the post-compaction
  summary — no longer title a session page or appear in its `## Prompts` list and
  count. One `ai-memory-core` predicate now decides "the user wrote this" for the
  session digest, the title picker and the profile harvest alike, extending the
  profile-only fix in #1855/#2041. Ordinary scaffolding such as an IDE context
  block stays listed as session history. Pages regenerate with the new rule on
  the next consolidation. (#2149)
- A session run under external capture (`AI_MEMORY_CAPTURE_OWNER` set) no longer
  consumes a pending handoff. The owner's own interactive runs share the project
  with the captured harness, so claiming the baton stole it from the work it was
  left for. Every hook bundle now sends `claim=0` on the handoff fetch when
  capture is externally owned — the native binary at all four of its delivery
  doors (SessionStart, Kimi's `UserPromptSubmit`, Hermes' `pre_llm_call`, Grok's
  `PostToolUse`), the POSIX shell bundle, the PowerShell bundle, and the
  generated TypeScript integrations (OpenCode, OpenClaw and their siblings). The
  server then offers the handoff, naming it and how to accept, without marking it
  claimed. A normal run claims as before. (#2148)
- `ai-memory run` resuming a session whose checkout now resolves to a
  different project that already holds its own sessions or pages now prints the
  exact commands to reconcile it — the `merge-project` dry run, the `--confirm`
  to apply, and the `.ai-memory.toml` marker alternative — instead of only
  pointing at `docs/lifecycle-ops.md`. (#1993)
- Fixed DSH hooks failing to parse under PowerShell on Windows. The generated
  command now starts with the `&` call operator, so the quoted executable path is
  invoked rather than read as a string expression. (#2134)
- Fixed the PowerShell hook wrapper not falling back to the stored bearer token
  file (`<data_dir>/auth-tokens/default`) when `AI_MEMORY_AUTH_TOKEN` is unset;
  its POSTs were rejected with 401 and dropped silently. (#2134)
- Fixed `move-session` leaving the session summary's Markdown file in the
  source project when the target already owned the session row. The route
  reported `moved` or `regenerated` while only the SQLite rows changed, and
  the watcher then recreated a live row in the stray project from the
  orphaned file. The file step now follows every project holding a latest
  page row for the session: `--pages move` relocates the file and
  `--pages regenerate` removes it, with the same collision checks in the dry
  run and the confirmed move, and a failed store step puts the files back.
  (#2137)
- `merge-project` run in a checkout whose `.ai-memory.toml` selects a server
  profile now merges on that profile's server. It took its default workspace
  from the marker but sent the dry run and the merge to the install's own
  server with the config bearer, so a same-named workspace there was merged
  while the profile's server was never asked. It now follows the marker like
  `rename-project` and `move-project`, fails before sending anything when the
  profile does not resolve, and still honours `AI_MEMORY_SERVER_URL` (#2150).
- Fixed `restore` replacing the live wiki and database even when it failed
  to save the archived configuration as `config.toml.from-backup` (#2064).
- Fixed `restore-agents` accepting backups with missing or invalid gzip
  trailers. It verifies the gzip stream before restoring any assets (#2065).
- Fixed an unreadable recovery journal blocking the hook spool drain in
  `ai-memory recover`. The command now reports both the drain result and
  the journal error while preserving the journal for repair (#2066).
- Kept plugins' `.claude-plugin/` and `.codex-plugin/` manifest directories in `backup-agents` archives. (#2070)
- Stopped the hook spool's retry against a mounted `server_url` from doubling its path. (#2071)
- Dropped an MCP URL's query and fragment before deriving the hook server URL in Pi install guidance. (#2072)
- Parsed a home `.ai-memory.toml` whose first-line route header follows a UTF-8 BOM. (#2073)
- Kept fenced code out of the A2 compaction summary, so a leading ~~~ block no longer opens a fence over the retained facts. (#2074)
- Kept `[auth].token_pepper` when `ai-memory init --force` rewrites an existing config, so existing native API keys keep working. (#2075)
- Skipped a non-UTF-8 transcript line instead of failing the scan that follows a Claude `/clear` or background resume. (#2076)
- Stopped indexing a protocol-relative Markdown link ([x](//host/a.md)) as the local page host/a.md. (#2077)
- Stopped the lint stale rule from flagging pinned pages and A2 compacted residues, which never decay. (#2078)
- Script and generated TypeScript hooks now stop the settings-marker walk at a marker that only sets [messaging] inbox_notice_on_prompt, like the native hook. (#2079)
- Shell hooks no longer send aliases=invalid for a home route when the hook's cwd holds a file matching the aliases array as a glob. (#2080)
- Shell hooks now match [routes.path] drive routes when the cwd is written with backslashes; awk no longer reads them as escapes. (#2081)
- Fixed memory_message_send delivering a message with a blank to_workspace or to_project to the caller's current project instead of refusing it. (#2082)
- Fixed structured LLM answers failing to parse when the text before the JSON object contained a {placeholder} in braces. (#2083)
- Kept a rule titled CON, NUL, AUX, COM1 or LPT3 on a portable _rules/ path instead of aborting its consolidation batch. (#2084)
- Fixed POST /admin/pending-writes/{id}/reject answering 500 instead of 409 for a proposal that was already decided. (#2085)
- The pending-handoff notice no longer reads "left 1 hour ago ago" or "left just now ago". (#2087)
- Kept accented Latin words whole when comparing queries for the feedback-signal boost, so unrelated Portuguese queries no longer match. (#2088)
- Session pages no longer name a bare tool-family label (file, non-file) in the summary or use one as the page title. (#2089)
- The post-compaction recap no longer drops its only prompt as a bare newline when its room is too small; the prompt is counted as omitted. (#2090)
- Automatic handoffs treat "ok\nthanks" and other whitespace-separated acknowledgments like "ok thanks". (#2091)
- Fixed memory_handoff_accept hiding every automatic handoff when called with a blank cwd. (#2092)
- Fixed the web session view answering 400 when the Jump to field is submitted empty. (#2093)
- Kept fenced code out of the SessionStart brief's L0/L1 excerpts. (#2094)
- Recognized a hook event ledger saved with a leading UTF-8 BOM, so it is no longer indexed and committed as a page. (#2095)
- Kept Kimi's native tool-call ids on appended tool calls and results so capture pairs each result with its call. (#2096)
- Kept Grok's native tool-call ids on tool calls and results so capture pairs each result with its call. (#2097)
- Kept a `%+X` sequence verbatim when decoding an Antigravity workspace `file://` URI instead of decoding it as a byte. (#2098)
- Launched Codex's `e`, `a` and `cloud-tasks` subcommand aliases like `exec`, `apply` and `cloud` in managed runs. (#2099)
- Fixed POST /admin/handoffs/expire expiring every open handoff when older_than_days was too large for the timestamp range. (#2100)
- Made the lint duplicate-title rule collapse whitespace, so titles differing only in spacing are flagged like the consolidator's collision guard groups them. (#2101)
- A signed-in user who opens a restricted project they hold no grant in now sees
  the refusal ("not authorized for …") in the web UI, instead of being
  redirected to the change-password form. The browser redirect sent every 403
  there except the root-only pages, so the user was told their password was the
  problem. Only the 403 for an account that must change its password redirects
  now. (#2104)
- `ai-memory run --yolo kiro` now launches with a `--trust-all-tools` that
  kiro-cli accepts, on both engines. kiro-cli takes the flag only as a `chat`
  option, but the wrapper appended it to the end of the arguments, so a launch
  without `chat` (a bare `kiro`, or a managed resume) put it at the root, where
  kiro-cli 3.1.0 exits with `unexpected argument`. On the v3 engine `--yolo`
  added nothing, on the belief that v3 had replaced the flag with
  `permissions.yaml`; Kiro documents `--trust-all-tools` as v3's session-wide
  trust, and v3 still applies `permissions.yaml` denies under it. The flag now
  goes right after `chat`, and a launch without a subcommand starts with
  `chat --trust-all-tools`. Other subcommands and help or version requests get
  no trust flag, an explicit `--trust-tools` choice is still never widened, and
  an `--agent-engine` other than v2 or v3 keeps the notice and no flag. (#2044)
- The web UI's "Log out" no longer claims a sign-out that did not happen. It
  went to the login page whatever `/auth/logout` answered, so a refused or
  failed request left the session active, and it was offered on a Basic
  sign-in and on a server without auth, where there is no browser session to
  end. It now leaves the page only once the session is gone, shows an error
  otherwise, and is hidden when there is no session. (#2108)
- The Docker image now builds from base images pinned by digest
  (`rust:1.95-slim-bookworm` and `debian:bookworm-slim`), so two builds of the
  same commit use the same OS and toolchain. Dependabot proposes digest
  refreshes monthly, keeping the base images' security fixes current. (#2109)
- Codex tool results written as an array of content items (MCP tool calls and
  `view_image` store their output that way) are now imported into the managed
  run ledger and `backfill`. Only a plain-string output was read, so these
  results were dropped without a loss note. The text items are joined the way
  Codex joins them; image and audio items are left out and reported as a loss.
  (#2111)
- An image in a Claude Code or Pi-family tool result (a screenshot, an image
  file read by a tool) is no longer copied into the managed run ledger and
  `backfill` as a JSON dump of the image block, base64 data included. The text
  parts of the result are kept, and each left-out image is reported as a loss,
  as the Command Code reader already did. (#2112)
- The compaction recap now escapes untrusted-history fence markers in the
  session id it prints in its header and footer, as the post-compaction anchor
  already did. A session id carrying fence markers added stray markers outside
  the block, so a reader matching them saw the wrong span as untrusted
  history. (#2114)
- `POST /admin/pending-writes/{id}/approve` for a proposal that was already
  approved or rejected (a double click on `/web/pending`, two reviewers) now
  answers `409 Conflict` instead of `500`. The proposal was found in scope but
  was no longer pending, so the store refused the approval and the handler
  reported that refusal as a server fault. The page keeps the first decision.
  (#2115)
- `POST /admin/restore-page` (and `ai-memory restore-page --from`) with a `rev`
  that does not exist, or that does not hold the page, now answers `404` instead
  of `500`, and no longer writes a `pre-restore-page` checkpoint before failing.
  A `rev` with surrounding whitespace, which the request already accepted as
  non-blank, is now trimmed before use instead of failing as unknown. (#2116)
- `ai-memory install-instructions` and `ai-memory uninstall` no longer delete
  your text when a `CLAUDE.md` or `AGENTS.md` holds an ai-memory start marker
  whose end line was removed by hand. The first install appended a new block,
  and every later install (or the uninstall) then treated everything from the
  stray start marker to the new block's end as the managed block, replacing
  or stripping the text in between. The block is now the one whose start
  marker comes last before the end marker, so the stray marker and the text
  after it are left as they are. (#2117)
- `install.sh` no longer deletes a directory or replaces a link it did not
  create. Every run replaces the lib dir whole, and the check before that only
  asked for a file named `ai-memory`, following links. A rerun with
  `AI_MEMORY_LIB_DIR` set to the bin dir found the link the first install had
  left there, deleted every other program in that directory, left `ai-memory`
  a link to itself and still reported success; a package manager's bin dir, a
  wrapper's own directory or a release unpacked by hand with the user's files
  in it went the same way. The installer now refuses a lib dir that is the bin
  dir or a directory above it, one that holds no release, and one holding
  anything the release does not ship other than the swap files an interrupted
  `ai-memory upgrade` leaves behind. It replaces the link only when it points
  at this install, so a link to a hand-built binary is left alone as
  `docs/install.md` says (#2120).
- `ai-memory status` no longer reports a reachable server as "server unreachable"
  when `/admin/status` answers with an HTTP error such as 401 Unauthorized or 403
  Forbidden. The local spool and recovery hints only claim unreachable status on
  genuine transport failures, and 401/403 responses clarify whether authentication
  is missing or root/admin privileges are required. (#2119)
- The idle auto-end (`[sessions] idle_end_after_hours`) ends a session that
  crossed into another project again. Since 3.4.4 a session's digest holds only
  one project's rows, while the end's guard counts the whole session, so such a
  session came back as lost on every tick and stayed open until the 48 hour
  abandoned close. The guard now compares against the whole session's count,
  read in the digest's own snapshot; the page still lists only that project's
  rows (#2124).
- The retention prune (`[decay] observation_retention_days`) no longer deletes
  the rows a session left in another project on the strength of its home
  project's page. Since 3.4.4 each project's page is built only from its own
  rows, so those rows were the last copy of that work. They are now kept unless
  that project holds a live page of the session, as the sweep's dry run also
  reports. Rows already pruned cannot be recovered (#2124).
- `ai-memory profile apply` no longer deletes the text after a profile start
  delimiter whose end line was removed by hand. The first run appended a fresh
  block after it, and the next run, or `--remove`, then treated everything from
  the leftover start line to the new block's end as the block. The end
  delimiter now pairs with the last start delimiter before it, as the routing
  block's does since #2117 (#2152).

## [3.4.4] - 2026-11-08

### Security

- `ai-memory upgrade` (and any managed launch that refreshes the native host
  client) now fails closed when the downloaded release archive does not match
  its published checksum, instead of installing the unverified binary. The
  `sha256sum -c` verification ran in a shell context where bash disables
  errexit, so a mismatch fell through to the install. (GHSA-f43g-26gw-x9pw)
- The previous-session history that `ai-memory run` hands the next harness on a
  switch is now filtered through the checkout's `[capture] ignore_paths` and the
  sanitizer, the same two filters every other path into memory uses. A file an
  operator kept out of ai-memory, or a credential in a tool result, no longer
  reaches the next agent through this dossier. (GHSA-h8wj-74hc-vjjp)
- The capture sanitizer stripped control characters and terminal escapes before
  matching, which could remove the word boundary an `aim_`/`ams_` key or an AWS
  access-key id was matched against, so a key glued onto a word by a stripped
  character was stored whole; the external `amk_` prefix had no rule at all.
  The three ai-memory prefixes are now matched without a left boundary (their
  distinctive 256-bit tail makes a false positive negligible) and `amk_` is
  covered; the AWS rule also accepts a percent-encoded byte before the key. The
  same fix lands in the `ai-memory-client` capture scrubber. Text already stored
  is not rewritten, so a credential that was actually captured should be rotated
  and the affected observations purged. (GHSA-6pmr-q79m-87vp)
- The CLI no longer echoes a live bearer token or a URL's embedded credential
  back to the terminal. `install-mcp`, `install-hooks` and `setup-agent` masked
  nothing when they printed a ready-to-paste config snippet (no `--apply`), so
  an inline `--auth-token` was shown verbatim; the Hermes and connection-pool
  blocks printed the token even on `--apply`. The token is now masked to a
  four-character prefix plus `[REDACTED]` on every printed path, while `--apply`
  still writes the real key to the config file. A server-profile URL that
  carries `user:pass@` is masked to `[REDACTED]@host` in `server list` and in
  the validation error, and a config-parse failure report (`failure_report`,
  `auth enable`'s manual-wiring fallback) redacts any `token`/`password`/`secret`
  assignment or URL userinfo it echoes back. (GHSA-6pmr-q79m-87vp)
- `ai-memory restore` no longer leaves the restored data group- or
  world-readable on Unix. The tarball is extracted with the archive's
  permission bits dropped, so under a normal umask the restored `db/` (the
  SQLite database holding API-key hashes and session text) and `config.toml`
  (the token pepper and provider credentials) landed at `0755`/`0644`. The
  restore now creates its roots and staging directories owner-only, locks the
  staged `wiki/` and `db/` roots and the two secret files down to the owner
  before swapping them into place, and leaves an existing, possibly shared,
  data dir's own permissions untouched. (GHSA-mhmf-rmgx-j388)
- A session that crossed repositories mid-flight no longer leaks one project's
  observations into another project's consolidated page. A session can hold
  observations in more than one `(workspace, project)`; the bounded SessionEnd
  reader gated on the scope but its snapshot queries then read every row of the
  session id, so consolidating into project A could publish project B's
  prompts, tool names and bodies into A's page. Every snapshot query now filters
  by the bound scope, and `memory_consolidate` resolves and authorizes the write
  target once, then binds the consolidation to exactly that scope
  (`consolidate_session_in_scope`) instead of re-resolving it, which closes the
  window in which a concurrent cross-project observation could move the write
  after the grant check. (GHSA-xfgc-hc4c-wj7h)
- A shared browser profile can no longer show one user another user's
  restricted `/api/v1` data. Every `/api/v1` read is grant-filtered (#708), but
  the workspace and project lists, the dependency graph, a project's page list,
  its recent pages and a single page read were still sent `Cache-Control:
  private, max-age=N`, so a browser could answer a later viewer from the first
  viewer's cached copy without the server running the second viewer's grant
  check. The list, graph and recent reads now use `private, no-store`, and the
  single-page read `private, no-cache` with its `ETag` so `authorize_read` runs
  on every revalidation. The server-rendered `/web` UI was not affected.
  (GHSA-462j-m6hw-9gpf)
- The macOS menu bar app no longer sends its saved bearer token to a server it
  was not saved for. The Keychain held one token with no record of its server,
  so changing the URL in Settings sent it to the new host, and with nothing
  saved the data dir's root bearer (`auth-tokens/default`) went to whatever URL
  was configured, including a remote one. Settings also applied the URL field
  400 ms after each typing pause, so a half-typed address briefly became the
  server receiving the token. A saved token is now bound to the server origin
  it was saved for and sent only there; the data dir's root token is sent only
  to a loopback server; and the URL applies on Return or when the window closes,
  not while typing. An existing saved token keeps working with the server it was
  already configured for. (GHSA-fqfw-62f9-3jhw)

### Fixed

- Approving an auto-improvement proposal that conflicts with a newer version of
  its page no longer notifies non-blocking observer webhooks. The approval rolls
  the file back and records nothing, but the observers were still sent the
  proposal's content as if it had been written, so a mirror could copy a page
  that never landed. Observers are now notified only when the approval writes
  the page, as `docs/admission-webhooks.md` already described. (#2068)
- Deleting a page no longer races a concurrent write to the same path. A plain
  delete (`memory_delete_page`, `ai-memory delete-page`, lint cleanup) took only
  the shared wiki lock, not the per-page lock that writes, restores and
  reindexes hold from the file rename to the index update. A delete landing in
  between could remove the file of a version the write had just recorded, or
  tombstone the page while the new file stayed on disk and came back on the next
  reindex. A delete now waits for that page's lock; other pages are not held up.
  (#2067)
- `install-hooks --agent cursor` now writes a `~/.cursor/hooks.json` Cursor can
  load. Cursor strips `//` (and `/* */`) comments before parsing, with a regex
  that ignores JSON string boundaries, so the `//` in the `https://`/`http://`
  server URL truncated the line, parsing failed, and Cursor silently dropped the
  whole file — no Cursor session was captured. Forward slashes are now escaped as
  `\/`, which is valid JSON that survives the comment strip and decodes
  unchanged (#2069).
- Fixed the native installer link when `AI_MEMORY_LIB_DIR` is relative (#2052).
- Corrected the 2.6.6 note that frontmatter reads exactly as before the
  switch to `serde-saphyr`. A few YAML 1.1 shapes read otherwise, and a page
  using one stopped indexing at that upgrade, with only a
  `reconcile reindex failed` warning in the server log:
  - a `#` glued to a closing quote or a block indicator
    (`title: 'x'# note`, `>#x`) is refused; put a space before the `#`;
  - U+2028 as a line break is refused; use a real line break;
  - inside a value, U+0085 and U+2028 are now plain characters: a quoted
    `x<U+0085>y` is no longer folded to `x y`, and the indentation after a
    U+2028 in a block scalar is kept.

  Tests now pin these readings. (#2040)
- Fixed XLSX imports that appended pronunciation hints to shared and inline
  cell values. Imported cells now keep their base text (#2048).
- The legacy JSON recent-pages endpoint now orders and limits results in
  SQLite using the project's existing recency index. Requests for a short
  list no longer load and sort the whole project (#2051).
- `ai-memory backup-agents` now also collects GitHub Copilot CLI skills, from
  `$COPILOT_HOME/skills` (default `~/.copilot/skills`) and the repository's
  `.github/skills`, the roots `install-skills --agent copilot-cli` writes, so
  `restore-agents` puts them back in the same places and no longer loses them.
  It follows `COPILOT_HOME` on the restoring machine and accepts no other
  Copilot or `.github` destination (#2037).
- A Claude Code subagent's tool event no longer reads the main conversation's
  token usage. It read the main session's transcript, took the response that
  started the subagent and moved the transcript cursor past it. With
  `drop_subagent_captures = true` the router then dropped the event, so that
  response never reached the token-usage ledger. The main conversation's
  next event now reports it (#2034).
- A Claude Code session's token usage now includes its subagents. Claude
  Code writes each subagent's turns to its own transcript,
  `<session>/subagents/agent-<id>.jsonl`, and the native hook read only the
  session's transcript, so the Token usage ledger and the session totals
  missed every subagent response. The hook now also reads those transcripts,
  with a cursor for each, on the main conversation's events and within the
  256 responses the server takes from one event. The session-end total and
  the close of an abandoned session add them too, and the session keeps the
  main conversation's model (#2031).
- Generated TypeScript hooks now leave native OIDC spool entries queued for
  `ai-memory hook-drain` to deliver with the right credentials. Their drain
  previously posted those entries without a bearer and removed them after
  a 401 from the gateway (#2050).
- Honored Kiro's explicit `--v2` selector when a managed workstream last used
  v3, so ai-memory no longer adds a conflicting `--v3` flag (#2049).
- `purge-project` and `purge-session` without `--confirm` now ask for their
  dry-run preview on the server the confirmed purge will use. In a checkout
  whose `.ai-memory.toml` selects a server profile, the preview went to the
  install's own server with the config bearer, so it could show another
  server's counts, or none, for a purge that `--confirm` then ran on the
  profile's server. A profile that does not resolve now fails the preview
  closed with the hook's reason, as it already failed the confirmed purge
  (#2056).
- Fixed managed launches using the ambient directory's server instead of the
  selected checkout's profile for workstreams, local state and transcripts,
  including jail preflight and project-split repair. `resume` and `continue`
  refuse a saved link whose checkout now selects another server (#2029).
- Fixed ignored hook session-end events binding an agent in the mismatch
  cache when the session does not exist. A later valid start can establish
  the session under its real agent; persisted mismatches still fail closed
  (#2029).
- The workspace and project names a repository's `.ai-memory.toml` declares
  no longer reach the terminal with their control characters. The scope note
  every marker-scoped command prints, the workspace-only note, and 34 more CLI
  lines that quote a workspace or project name (from the marker, a flag or the
  server) printed them as written, so a cloned repository could retitle the
  terminal or reorder a line with an OSC sequence or a bidi control. They now
  go through the same neutralizing helper as the lines around `ai-memory run`,
  and so do the folder paths in the "Next time" line a jailed run prints when
  it quits (#2058).
- DSH hooks no longer fail to fire on Windows. `install-hooks` and
  `setup --agent dsh` wrote the bridge's `configPath` with a `\\?\` verbatim
  prefix, which the Node plugin's `fs.readFileSync` resolves as a relative
  path and fails to load, so no hooks registered. The generated `configPath`
  is now a plain drive path (#2032).
- Fixed a race in the TypeScript SDK where a tool call waiting on an
  `initialize` response could re-adopt a session that a concurrent
  `capabilities({ refresh: true })` had already superseded, routing later
  calls to the retired session (HTTP 404). A superseded handshake no longer
  overwrites the live session or sends its handshake notification (#2047).
- Profile harvest no longer promotes a Claude desktop app sub-session's
  agent-written brief as one of the user's habits. Its fixed shared-notes
  footer, which ends in a `side-session-notes/` path, now marks the whole
  first prompt as agent-written, so neither the brief nor its local
  filesystem path reaches the profile or an evidence quote (#2041).
- Grok backfill no longer drops a later byte-identical transcript record. Two
  identical JSONL lines hashed to one record id, so the second reached ingest
  under the first's key and was deduplicated away. Repeated records now carry
  a deterministic occurrence suffix that agrees between a full backfill and an
  incremental cursor replay, while every unique record keeps its
  rewrite-stable id (#2053).
- `merge_project` now preserves all recovery and session attributes on migrated
  `ingest_keys` rows (`session_id`, `agent_kind`, `observation_kind`,
  `event_identity`, and `recovery_retained`). Previously, only the original
  four columns from schema V33 were copied, clearing those five fields to `NULL`
  or `0` on the target project, causing premature TTL deletion of recovery keys
  and false `StoreError::SessionCollision` errors on replay (#2061).
- The Windows installer (`install.ps1`) no longer deletes an existing
  destination. It refuses an existing directory, file or link before
  downloading, copies the release into a new sibling staging directory and
  publishes it only while the destination is still absent; a failed copy or
  publication leaves the destination untouched and names the staging
  directory to inspect (#2060).

## [3.4.3] - 2026-11-06

### Changed

- `ai-memory run --yolo` is now the only yolo switch. For Claude it also
  forces `bypassPermissions` over a `defaultMode` in your settings, which
  used to need `--true-yolo`; other harnesses are unchanged. `--true-yolo`
  still works as a hidden alias of `--yolo` (on `run`, `show`, `continue` and
  `resume`) and prints a one-line note in a terminal. The `claude_true_yolo`
  config key and `AI_MEMORY_CLAUDE_TRUE_YOLO` still load but are ignored;
  `ai-memory run` asks you to remove them. The line printed after a jailed
  run now repeats the launch with `--yolo`. Claude's own `ask` rules still
  pause the run, and the `--yolo` warning and ai-jail offer are unchanged
  (maintainer request).

### Fixed

- The abandoned-session sweep no longer queues an auto-improvement review for
  every session it closes. Closing a session stamps `ended_at`, which made it a
  scheduled review candidate, so the first sweep after an upgrade could queue
  every long-idle session at once. The sweep now parks a claim for each session
  it closes, in the same transaction. A real `SessionEnd` with new observations,
  or a handoff that reopens the session, removes the claim. The experience pass
  no longer counts these sessions, and manual `ai-memory auto-improve
  --session-id` still reviews them (#2026).

- The built-in `api_key` sanitizer rule no longer starts inside an ordinary
  word. Because nothing anchored its left side, `sk-` matched inside
  identifiers such as `task-release-…`, `disk-usage-…` and
  `background-task-…`, and the captured text or wiki page kept
  `ta[REDACTED:api_key]` instead of the word. That corruption is
  irreversible, and it turned page paths, branch names and cross-references
  into dead links. A match no longer starts right after an ASCII letter, so
  a key after punctuation, a space, a digit, `_`, a CJK character or a
  percent escape (`%3D`) is still redacted. The Stripe `sk_live_`/`rk_live_`
  rule had the same flaw (`task_live_…`, `network_live_…`) and is anchored
  the same way. The scrub shared by the relay and importer companions now
  uses the same anchor, so it also redacts a key glued to `_`, a digit, a
  CJK character or a percent escape (#2025).

- `ai-memory mcp-bridge`, the stdio entry most clients use on a token-file
  install, now includes `resultType: "complete"` in the `tools/list` and
  `tools/call` results it forwards to a client on MCP revision 2026-07-28.
  That revision requires the field, and a strict client such as
  `@modelcontextprotocol/client` 2.2 rejected the tool list and reconnected
  forever with no tools. Clients on an older revision still receive results
  without it, and the direct HTTP endpoint already sent it (#2022).

- The project page's tabs work again when the web UI is shown in a language
  other than English. Their script looked up the tab bar by its English
  accessible name, so a Portuguese page left every tab panel hidden. The
  script now finds the tab bar by a fixed attribute, and a test rejects any
  web UI script that selects elements by translated text (#2024).

- A hook event whose session was first captured under another agent label is
  no longer accepted with `202` and then dropped without a trace on every
  delivery. The server logs the drop once per session, naming the agent that
  holds the session, and answers that caller's later `POST /hook` events for
  the session with `409` and `{"error":"agent_mismatch","bound_agent":"…"}`,
  so a client can tell what happened. Only the session's own operator learns
  the bound agent; another operator's events for the same id get the same
  opaque drop as before. Every first-party hook client treats the 409 as
  final, and the native client no longer spends retry attempts on it. Drops
  still count under `dropped_collision` in `ai-memory status` (#2023).

- A handoff begun with `memory_handoff_begin` from a client that forwards its
  hook session id (the session-aware bridge, OpenCode 2) now records that
  session, its harness and its cwd, as `memory_message_send` already did,
  instead of `from_agent: "other"` and no session. The id counts only for a
  session the server recorded in the handoff's project for the same operator.
  The handoff stays a manual one (migration V101 adds a `manual` flag), so it is
  still delivered ahead of automatic batons and never swept with them.
  `memory_handoff_accept` now returns the row after the claim (`state:
  "accepted"`, `accepted_at`, `accepted_by`) rather than the open row it read
  before claiming it (#2014).

- A session that ends, or finishes a turn checkpoint, while its own
  `memory_handoff_begin` handoff is still open no longer leaves an automatic
  template handoff beside it, and writing the explicit handoff expires that
  session's earlier automatic one, so no stale pending handoff is left behind.
  The startup handoff block now names the source session's
  `sessions/<id>.md` page, where opt-in SessionEnd LLM consolidation writes the
  session's open items after the template handoff was created (#2012).

- `ai-memory upgrade` no longer rewrites the OpenCode 1 plugin after OpenCode
  itself moved to 2.x. It probes the installed OpenCode first, so on 2.x it
  writes `ai-memory-opencode2.ts` and removes the old `ai-memory.ts` that
  OpenCode 2 refuses to load ("Plugin must export a default definition with an
  id and an effect or setup function") (#1887).

- After `/resume` or `/clear` in Claude Code, unscoped `memory_*` calls
  through the session-aware `mcp-bridge` no longer fall back to
  `default/scratch` (reads) or refuse with "the active-project pointer does
  not match this caller" (writes). The bridge keeps its launch-time session
  id, so its pointer lookup missed. It now sends its launch directory's
  project in two headers, and the server uses that project only when the
  session's own pointer does not resolve. A pointer the hooks published still
  wins, the project is authorized like an explicit scope, and a directory
  that resolves to no project keeps the old behaviour (#2005).

- Commands that work on the checkout they run in (`run`, `resume`,
  `continue`, `workstreams`, `doctor`, `search`, `read-page`, `write-page`,
  `handoffs`, `message` and the other project-scoped commands) now reach the
  server that the nearest `.ai-memory.toml` selects with `server = "<name>"`,
  with that profile's stored token, the same way hooks route capture. Before,
  they used the configured server and fell back to `127.0.0.1`. A profile
  that does not resolve fails the command with the hook's reason instead of
  falling back. Roots are matched against the directory as the shell names it
  (`PWD`, when it is the same directory), as the hooks match the harness's
  cwd, so a checkout under a symlink or macOS's `/var` routes the same for
  both. `AI_MEMORY_SERVER_URL` still wins, and `run --jail` refuses a
  profile-routed checkout because the jailed run cannot read the profile's
  token (#2016).

- A section that `memory_patch_page` adds now gets a blank line before and
  after its heading, so the page no longer reads as one run-on block and
  passes Markdown linters (MD022). The docs now say that an `end_of_page`
  append means the end of the page that was read, so it lands before a
  section the same batch adds (#2015).

- `ai-memory run --jail` no longer shows two access checklists with ai-jail
  3.0.1 or newer. It names the harness for ai-jail (`--harness`), so wrapper
  flags such as `--jail-map` no longer hide it, and ai-jail's own review is
  the only one. What the session needs is passed as grants that ai-jail
  applies without a prompt: the harness's login state, the `AI_MEMORY_*`
  variables, and only that harness's own API key, so a Claude jail no longer
  receives OpenAI or Gemini keys. A memory server on the same machine is
  reached through one forwarded port instead of the full network. Before
  launching, ai-memory asks ai-jail whether the sandbox can start and stops
  with ai-jail's reason when it cannot or when saved access no longer matches
  the machine. ai-memory's own screen keeps only the extra folders. Older
  ai-jail releases, and Copilot and Command Code, keep the previous launch
  (#2020).

- A project name no longer turns ambiguous because an empty leftover project
  holds it literally. When a remote-derived name such as `acme-api` matches
  both the project that owns that repository and an empty project created
  under the literal name, reads, writes and `memory_message_send` now reach
  the repository owner. A leftover that holds data, or any restricted
  candidate, still refuses, and the error now says which holder owns which
  repository, which project name to pass instead, and the
  `rename-project --project-id` command that moves an empty holder out of the
  way. The server also logs such a leftover at startup (#2018).

- A line printed while a command keeps going, such as a recoverable error
  during `ai-memory run`, `uninstall`, `restore` or the project-split
  repair, or a lifecycle hook warning, is now neutralized like the final
  failure report, so a value read back from the server cannot reach the
  terminal as an escape sequence. That covers the names these lines quote
  too: workstream, project, workspace and server-profile names, session ids
  read from harness transcripts, the lines `recover`, `resume`,
  `continue`, `finalize-session` and `workstreams` print about them, and
  any other command's line that quotes an error or a reason (`upgrade`,
  `setup`, `doctor`, `install-hooks` and others). The sanitizer also covers the direction
  marks (U+061C, U+200E/U+200F) and the zero-width space, word joiner and
  byte-order mark (U+200B, U+2060–U+2064, U+FEFF) it used to keep. The
  zero-width joiner and non-joiner still print, since emoji sequences and
  Persian or Indic text need them (#2000, #2010).

- `ai-memory handoffs --expire-all` now reports the sweep, and explains why
  it refuses without `--confirm`, in the selected language, and neutralizes
  terminal controls in the workspace and project it echoes. Those were the
  last English-only lines in that command while the rest of it already
  followed the catalogs (#2011).

- Search now matches the parts of a hyphenated or underscored word: `alpha`
  finds a note that writes `foo-bar-alpha`, `memory` finds `ai-memory`, and
  the whole token keeps matching too. A `title:` or `body:` filter reaches
  the parts as well. The page and observation search indexes gained a second
  spelling of the same text (migration V100), so the tokenizer stays as it
  was and no stored row changes. The first start after upgrading rebuilds
  both indexes once, which takes longer on a large store, and they grow to
  roughly twice their previous size. A 3.4.2 binary refuses a store this
  release has upgraded, so keep a backup if you may need to go back (#2013).

- The dashboard's icons no longer show as empty boxes on macOS. The three
  shipped web fonts are Latin subsets, so the geometric and symbol
  characters the templates use as icons fell through to the platform UI
  font, which on macOS carries only 4 of the 17. The text font stacks now
  name the symbol fonts macOS, Windows and Linux ship (Apple Symbols, Segoe
  UI Symbol, Noto Sans Symbols 2, DejaVu Sans) after `system-ui`, so Latin
  text keeps its font (#2003).

- The forget sweep's decay cleanup no longer logs a failure when a session
  is purged after the sweep has listed its decayed page and the purge could
  not remove the page file. The leftover file is left unindexed, so the
  purged summary stays deleted, and the cleanup finishes (#1999, #2007).

### Security

- `ai-memory restore` no longer brings back the parts of the wiki's git
  directory that git runs or follows. It restores git's data (objects, refs,
  logs, HEAD, the index) and writes a fresh git config; hooks, the archived
  config, worktree and submodule metadata, alternates and any nested
  repository are left out and named in the output. A backup from someone else
  could otherwise make a later `git` command in the wiki run a program.
  Reported by Daniel Pinto (@Cayan).
  ([GHSA-w734-2f7h-6qcp](https://github.com/akitaonrails/ai-memory/security/advisories/GHSA-w734-2f7h-6qcp))

## [3.4.2] - 2026-11-05

### Added

- `ai-memory run`'s ai-jail checklist now remembers each checkout's answers,
  so the next launch shows the same marks and Enter is enough. Each
  pre-checked row says why it is recommended, the header says when the
  answers were saved and what changed since, and `reset` goes back to the
  recommendation. The answers live in ai-memory's data directory
  (`jail-choices.json`), never in the repository (#1998).
- Added extra folders inside ai-jail, for example a sibling project the agent
  should study: `f` in the checklist opens a folder picker that starts next
  to the checkout (type to filter, Space to select, Ctrl+W for read-write),
  and `--jail-map DIR` / `--jail-rw-map DIR` do the same from the command
  line. Your home, `/`, credential folders and ai-memory's own data directory
  are refused with the reason. Needs ai-jail 2.15 (#1998).
- When a jailed session started from the checklist ends, ai-memory prints the
  `ai-memory run` line that repeats its choices, including the `--jail=` list,
  the folders and the harness (#1998).

### Changed

- The `--yolo` warning, the ai-jail offer, the checklist and the post-run
  harness menu are shorter and use color and icons to mark what matters (a
  credential, host root, a recommendation). Plain text without a terminal or
  with `NO_COLOR` (#1998).

### Fixed

- The project-split repair now joins the two projects instead of only
  renaming them. 3.4.1's two renames left the repository identity on the
  archived project, so identity-based capture and the checkout's saved
  project binding kept reaching it. The server now moves the identity onto
  the project that holds the sessions (`POST /admin/adopt-project-identity`),
  and `ai-memory run` re-points the checkout. The new `ai-memory repair-split`
  command applies the same repair off a terminal and to pairs already renamed
  by hand (#1993).
- Cancelled the project-split repair when the confirmation input reaches EOF
  without an answer, so closing the prompt does not rename either project.
  Pressing Enter still accepts the default (#1993).
- Preserved empty XLSX shared-string entries during document import so later
  cells keep their text instead of reading the next entry or failing with an
  out-of-range index (#1995).
- The claude-mem importer now writes an observation's facts and file lists,
  and a summary's file lists, as bullet lists. claude-mem stores them as JSON
  arrays, which imported pages showed as written
  (`["src/cache.rs","src/db.rs"]`), and each empty list added a section
  holding `[]`. File paths are code spans, an empty list adds no section, and
  a value that is not a JSON array of strings is kept as written. A rerun
  writes the new layout over a page the 3.4.0 importer wrote, keeping the old
  version in the page's history; a page edited since is still refused (#1996).
- Prevented `POST /admin/restore-page` and MCP `memory_restore_page` from
  recreating purged session summaries. Admin restores return 409; MCP
  restores refuse the checkpoint before writing. Refusals leave the index
  and disk unchanged. A live current manual page at the same path remains
  restorable. A version without `session_id` cannot be distinguished from a
  legacy summary: it restores while a live manual page holds the path, and
  is refused when no live replacement exists (#1989).
- Sanitized server-provided text in human CLI output, including HTTP error
  messages and the error report a failed command prints on exit. Terminal
  controls and Unicode direction and line controls now display as `?`, while
  JSON output, document line breaks and tabs are preserved (#1987).
- Fixed shell hooks injecting redirect and error response bodies as handoff
  or brief context. Only 2xx responses now supply context, with the response
  body preserved across all three authentication modes (#1986).
- An OMP ranged read of a file that `[capture] ignore_paths` excludes, such
  as `secrets.env:1-20`, is now dropped like the bare name. OMP's `read`
  takes its line selector in `path`, and its `read` and `write` name archive
  members and SQLite tables the same way (`vault.zip:notes/a.md`,
  `app.db:users:42`), but capture matched the path as spelled, so an
  exact-file or extension pattern missed it and the generated OMP extension
  posted the content. The capture policy and the extension now also match
  every part of an OMP `read` or `write` path before a `:` or `?`, and the
  opt-in file index keys such a call by the file OMP reads (`src/app.ts` for
  `src/app.ts:5-9`). OMP and Pi file-tool paths that the harness rewrites
  before opening are matched as rewritten too: a stray leading `:` (OMP), a
  leading `@` and a `file://` URL, so `@secrets.env` in Pi or
  `@/repo/secrets.env` in OMP no longer slips past the exclusion. Run
  `ai-memory upgrade`, or re-run `install-hooks --agent omp --apply` (or
  `--agent pi`), to regenerate the extension (#1990).

## [3.4.1] - 2026-11-05

### Fixed

- `ai-memory run` no longer fails with `409 managed run is not active` when it
  resumes a session captured before the repository had its git remote. That
  session lives in the project named after the folder, while the run resolves
  the remote-derived name. The server now reports the split with a
  `native_session_in_other_project` conflict that names both projects (only to
  the operator and harness that recorded the session). When the remote-derived
  project is still empty, `ai-memory run` offers on a terminal to rename it
  aside and give the folder-named project its name, then starts the session
  again; nothing is deleted, and the project id keeps every session,
  observation and page. Off a terminal it prints the two `rename-project`
  commands instead (#1993).

## [3.4.0] - 2026-11-04

### Added

- Added Scoop publishing to the maintainer's bucket: on Windows,
  `scoop bucket add akitaonrails https://github.com/akitaonrails/scoop-bucket`
  then `scoop install ai-memory`. Each tagged release pins the manifest to the
  Windows zip and the SHA-256 the release publishes, and pushes it to the
  bucket. `ai-memory setup` records Scoop's `apps\ai-memory\current` junction
  in the logon entry, hook commands and MCP entries, never the version
  directory that `scoop cleanup` deletes. `ai-memory upgrade` refuses a Scoop
  install and points to `scoop update ai-memory`.

- Added a post-compaction anchor, `GET /recap?mode=anchor`: a small,
  read-only block (default 2,000 chars) with a session's first and latest
  operator prompts, read across every compaction, behind the recap's own
  read-access and owner gates. `memory_read_session_observations` accepts
  `session_id: "current"` when the client forwards its hook session id, and
  refuses it otherwise. The "reload context" recap now also treats Devin's
  `post-compaction` as a compaction boundary (#1983).

- Added a post-compaction rule to every instruction surface ai-memory
  installs: the `AGENTS.md`/`CLAUDE.md` routing block (full and compact), the
  MCP handshake instructions, the handoff and retrieval skills, and the Grok
  rule. After a context compaction the agent re-grounds on ai-memory before it
  continues, reading the injected post-compaction anchor or else its session's
  prompts through `memory_read_session_observations` (`session_id: "current"`,
  `kinds: ["user-prompt","stop"]`), and trusts those prompts over the summary.
  Harnesses without a post-compaction hook (Gemini CLI, Cursor, Copilot CLI,
  Kimi Code, Grok, Kiro, Cline, Muse) rely on this rule alone. `docs/usage.md`,
  `docs/support-matrix.md`, `docs/ARCHITECTURE.md` and a cookbook recipe for
  long sessions on a small context window describe the automatic and manual
  paths (#1983).

- Added automatic re-grounding after a context compaction. When Claude Code,
  Codex or Factory Droid fires `SessionStart` with `source: "compact"`, the
  native hook skips the startup packet (no handoff claim, recovery snapshot
  or brief) and injects the session's post-compaction anchor from
  `GET /recap?mode=anchor` instead; it prints the usual empty reply when the
  anchor is unavailable. Any other harness that sends a `compact` source,
  through the native hook or the shell and PowerShell fallback hooks, also
  skips the startup packet and gets the empty reply, without an anchor. The
  generated OpenCode V1 and V2 plugins fetch the anchor when a compaction ends
  and add it to every later model call until the next one, and each adds one line to the compaction request naming the
  session id and saying where its record lives. `startup`, `resume`, `clear`
  and "reload context" behave as before (#1983).

- Added per-task LLM provider and fallback profiles for consolidation, bootstrap,
  auto-improve, experience, dream, lint, profile, rerank, and query answers
  (including explore). Tasks without an override share the default provider;
  an override uses only its own fallback chain and can run without a global
  provider. CLI and web health identify each configured task (#1969).

- Added `providers.llm_workloads_started_ms` to `/admin/status`: the Unix time
  in milliseconds when the per-workload LLM counters started. The counters
  still reset on restart, and two snapshots with the same value measure one
  window (#1981).

- Added a default scope to `ai-memory mcp-bridge --no-session-id`: a tool call
  that names no workspace, project or global scope goes to the project of the
  directory the client launched the bridge from, resolved as the CLI resolves
  one (the nearest `.ai-memory.toml`, else the git remote). An explicit scope
  is still forwarded unchanged, and a directory outside any marked tree or
  checkout, or one routed to another server, gets no default (#1979).

- Added an opt-in file path index, `[ingest] index_file_paths` (off by
  default). The native hook client and the generated TypeScript integrations
  (OpenCode, OpenCode 2, OMP, Pi, OpenClaw) send the checkout-relative path of
  the one file a kept file-tool PostToolUse named, in a versioned
  `_ai_memory_file` field the server always strips, and the server stores it
  on the observation after its own capture inspection and the sanitizer
  check. An `ignore_paths` exclusion never sends a path. A set of
  `file_path_*` counters in `/admin/status` and `/admin/metrics`
  (`ai_memory_hook_file_paths_total`) records why each other file-tool event
  got none, with no path or scope label; `/admin/status` also reports when
  the counters started (`started_ms`). A new internal store read maps a path
  to the sessions the caller may read (#1843).

- Added a per-execution opt-out of the automatic handoff: a session whose
  hooks run with `AI_MEMORY_AUTO_HANDOFF=off` still gets its summary page and
  consolidation but leaves no baton at its end or turn checkpoint, while every
  other session keeps `[handoff] create_on_session_end`. The native hook, the
  shell and PowerShell bundles and the generated TypeScript plugins forward it
  as `auto_handoff=0` (#1951).

- Added repository file references to pages: `memory_write_page`,
  `memory_write_pages_batch` and the admin write accept an optional
  `source_files: [{path, commit}]` (up to 16 repository-relative paths, 7-64
  hex commit ids), and a checkpoint restore keeps it. The key is separate from
  OKF `sources`, which keeps the page's session provenance. The server never
  reads those files; a client compares each entry with its checkout and records
  `stale` feedback when one changed. The TypeScript SDK sends it as
  `sourceFiles` and `pages.update` carries it over (#1957).

- Added a dropped-fact report to the opt-in dream pass. For each applied merge
  it lists the keep-tokens (file paths, identifiers, error codes, URLs) that a
  source page had and the merged survivor lacks, as `dropped_keep_tokens` on
  `DreamReport.merges`. A token counts as kept only when the survivor holds it
  as a whole token. The server logs one warning with the survivor path and the
  number of dropped tokens; the tokens themselves are logged only at debug.
  Merges still land, and every source stays recoverable with `restore-page`
  (#1958).

- Added a guarded `memory_write_pages_batch` MCP tool for companion imports:
  1-100 conditional page versions are admitted and persisted atomically in one
  existing project, with bounded bodies, duplicate-path rejection, ordered
  results, and one wiki checkpoint. Exact page reads and writes can now target
  an existing project by stable `project_id` without creating a name-only
  duplicate. The optional `ai-memory-importer claude-mem` command uses these
  contracts to plan or import supported claude-mem SQLite schema families from
  a WAL-consistent read-only snapshot, with explicit project mapping,
  client-side sanitization, sensitive-record exclusion, exact-body resume, and
  dry-run by default (#1840).

- Added a document-embedding cache to the `ai-memory-eval retrieval`
  benchmark. Local-embeddings runs store each haystack page's vector under
  `evals/.cache/embeddings/`, keyed by provider, model, dimension and a hash of
  the page text with the replay's wall-clock timestamps masked, and later runs
  reuse it. Query embeddings and ranking stay live. `--no-embedding-cache`
  runs cold. The server side is an eval-only variable the harness sets; normal
  configuration has no such setting (#1973).

- Added `ai-memory-eval retrieval-compare`, which pairs two saved retrieval
  reports by question and lists the questions whose first hit moved, the
  cutoffs each crossed, and how many moved per question type. `--fts` marks
  moved questions whose row equals the same build's FTS run, which is how a
  local query that ran without its vector shows up (#1854).

- Added `bootstrap_max_concurrent` (`AI_MEMORY_BOOTSTRAP_MAX_CONCURRENT`,
  default 1, unchanged) so bootstrap runs for different projects can call the
  LLM at the same time. One server-wide mutex held every run for its whole
  length, mostly LLM calls, which left a batching local provider almost idle
  while many repositories bootstrapped. Runs for the same project still wait
  for each other, and the wiki's own commit lock still serialises the git
  commit (#1890).

- Added MCP 2026-07-28 lifecycle support by moving the server and stdio
  bridge to rmcp 3.8. The HTTP transport answers `server/discover` and serves
  requests carrying complete per-request version metadata statelessly, while
  the legacy `initialize` handshake keeps working for 2024-11-05, 2025-03-26
  and 2025-06-18 clients; `--http-stateful` now governs only that legacy
  session mode, and rejects a session-less request with 400 instead of 422. `mcp-bridge` answers a dual-era
  client's discovery probe itself, absorbs the cancellation such a client can
  send after timing the probe out, and forwards multi-round tool results
  without resolving them locally (#1924).

- Supported optional `AI_MEMORY_LLM_COMPAT_STREAM` (`llm_compat_stream` in `config.toml`)
  to explicitly set the `stream` field for `openai-compat` Chat Completions requests,
  preventing gateways from defaulting to SSE. Both Docker wrappers forward the
  setting to helper commands such as `llm-test`. Set `false` for non-streaming
  JSON; `true` is rejected because the Chat Completions transport cannot decode SSE (#1906).

- Added Brazilian Portuguese to the web interface and to human CLI output,
  through embedded Fluent catalogs for `en` and `pt-BR`. The CLI language comes
  from `--language`, `AI_MEMORY_LANGUAGE` or the top-level `language` config key
  and defaults to English, so existing output does not change. The web interface
  follows `Accept-Language` and has a language selector that saves a cookie.
  Help, prompts, status lines and command errors are translated at the display
  boundary; JSON, MCP payloads, logs, stored content and generated configuration
  keep their existing representation. See `docs/localization.md` (#1912).

- Made the profile's LLM output budget configurable through
  `[profile] max_output_tokens` (`AI_MEMORY_PROFILE__MAX_OUTPUT_TOKENS`,
  default 2000, unchanged). The ceiling was hardcoded, and local thinking
  models can spend part of it on their reasoning block before the
  structured JSON, ending the call at `finish_reason=length` and dropping
  the pass to the zero-LLM fallbacks (#1877).

- Made workspace, project, and agent dashboard metric cards link to the
  project list, session/event tables, Knowledge view, or harness-filtered
  Token usage view that explains each count (#1868).

- Added two off-by-default retrieval signals. `[retrieval] feedback_demotion`
  lowers the authority of a current page version carrying open `stale` or
  `wrong` feedback until a rewrite supersedes it. `[retrieval]
  query_signal_weight` records a sanitized, project-scoped association when
  the same session reads a query hit or marks it helpful, then boosts that
  page for later similar queries; the boost is capped by lexical similarity
  and the number of distinct sessions, and a rewrite clears it. Only callers
  with write access record associations, `not_helpful` withdraws one, and
  purging a session deletes the ones it wrote. Both
  contributions appear in `memory_query(explain=true)`, and both weights
  default to `0.0`, leaving ranking and capture unchanged (#1941).

- Added `[messaging] inbox_notice_on_prompt` to `.ai-memory.toml`. A Claude
  Code session in an opted-in project receives the count-only pending-mail
  notice on prompts, deduplicated until the count or inbox names change. A
  session-aware `mcp-bridge --channel inbox` can push the same notice into an
  idle session through Claude's experimental `claude/channel` (loaded with
  `claude --dangerously-load-development-channels server:<name>`); the flag
  stays off by default while channels remain a research preview. Both poll a
  new read-only `GET /handoff?inbox_only=1` form that claims nothing and
  leaves the active project alone. Message text never enters a notice (#1942).

- Added `[recovery] deliver_on_session_start = false` to `.ai-memory.toml`.
  The per-project opt-out suppresses the unfinished-session recovery snapshot
  and its backfill marker without closing the source session. Handoffs,
  managed context, briefs, the profile digest and the inbox notice remain
  independent and unchanged (#1865).

- Allowed `memory_briefing` callers to include up to 50 recent sessions so
  agents can see active harnesses in a busy project (#1934).

- Allowed MCP agents to address messages to a registered harness and record
  the sender harness (#1935).

### Changed

- The MCP server instructions now carry a one-line index of every tool right
  after the scope and trust core, ending within the 4,096 characters current
  Claude Code keeps. Claude Code defers ai-memory's tools behind tool search,
  and the cut used to land inside the first tool's routing, so the other 26
  tools had no routing before Claude loaded them. A test keeps the index
  complete and under the limit (#1980).

- `[[llm_fallbacks]]` entries now honor `api_key_env` for `copilot` and
  `anthropic-oauth`, which used to ignore it and send the native token.
  `openai-oauth`, `codex` and `cursor` have no key to override, so an entry
  for one of them that sets `api_key_env` now fails `ai-memory serve` startup
  instead of silently ignoring the variable; remove the key to keep the native
  login. A `copilot` fallback's `base_url` now also sets its API endpoint when
  `COPILOT_API_URL` is unset (#1969).

### Fixed

- The sanitizer now redacts ai-memory's own credentials. A hook spool entry
  stores the static root bearer under a bare `token` key, which no rule
  matched, so an agent printing a spool entry while debugging delivery
  stored the server's root token in the observation. A `token` key with a
  value of 32 or more characters is now redacted in JSON (escaped or not),
  TOML, YAML and `TOKEN=` form, and so are `aim_` API keys and `ams_` session
  secrets anywhere in the text. The external-capture client scrub follows
  the same rules, and also reads a quoted or escaped JSON key now (#1982).

- A shell call with a quoted `(` or `{` next to a `/`, such as
  `awk '{print $1/2}'`, `jq '(.a // "x")'` or `echo 'a/{b'`, was spooled
  metadata-only with no output, even with no `.ai-memory.toml` anywhere. The
  marker lookup read the quoted character as a glob group or brace spanning
  the separator and gave up on the call. A shell does not expand either one
  inside quotes, so the native hook and the generated integrations now read
  it as text. An unquoted brace expansion or zsh glob group that spans a
  separator still makes the call metadata-only, and quoted braces that list
  alternatives are looked up once per alternative (#1977).

- A failed Cursor Agent CLI call returned an error that quoted the CLI's
  stderr, or its answer when that was not JSON, without the secret scrub
  HTTP provider error bodies already get. Those errors are logged, so a token
  the child echoed could reach the server log. Both excerpts now go through
  the built-in sanitizer before they are cut, which also strips terminal
  control sequences (#1978).

- An idle `serve` no longer spends 25-40% of a core on a large wiki. The
  watcher's 30-second reconcile pass reindexed every page file on every tick,
  which cost two or three store round trips per page even when nothing had
  changed: 10 to 20 seconds of work per tick on a 43,000-page wiki. The pass
  now skips a file whose size, mtime, inode and change time match the pass
  that last indexed it, so an idle tick only walks the tree. A file whose
  timestamps are less than five seconds older than the pass is still reread,
  so a same-size edit landing within the filesystem's timestamp granularity
  is not missed. The first pass after startup still reads every page (#1975).

## [3.3.3] - 2026-11-03

### Fixed

- The observation prune (`[decay] observation_retention_days`) checked "summary
  page still alive" on the heuristic page `sessions.summary_page_id` names. The
  LLM worker rewrites that page as a new version, so once decay evicted the
  rewrite the prune deleted the session's last copy, and the dry run counted
  it. The check now asks for a live head at the page's path (#1961).

- The `ai-memory starting` line that every command logs at startup no longer
  prints the `user:pass@` part of a configured server URL. Neither do the
  thin-client errors for an unreachable server or a failed request, `setup`'s
  MCP check, the warning about an ignored ambient `LLM_BASE_URL`, or the
  `auth enable` line for an MCP entry that targets another server. All of
  them now use the helper the `mcp-bridge` connection errors adopted in 3.3.2
  (#1960).

- `install-hooks --agent cursor` no longer writes the default data dir into
  `~/.cursor/hooks.json` when that path needs quoting. On macOS the default is
  `~/Library/Application Support/ai-memory`, and a headless `cursor-agent -p`
  run whose commands carried that quoted path captured nothing. The hook finds
  the default itself, so those commands need no quoting. A space-free default,
  such as the usual Linux path, and any custom data dir are still passed.
  `ai-memory upgrade`, or re-running `install-hooks --agent cursor --apply`,
  replaces the old entries (#1949).

### Security

- A password or API key printed by a tool is now redacted when the result
  arrives as an object, the shape Claude Code's Bash `PostToolUse` always
  takes (`{"stdout", "stderr", "interrupted"}`). Such a result is stored as
  compact JSON, so the sanitizer saw `\"` and `\n` where its rules expected
  a quote and a line break: a `"db_password": "..."` in a printed config, a
  quoted TOML or YAML value, `"Authorization": "Basic ..."` and any `.env`
  key past the first line were stored in clear while the same text as a
  plain body was redacted. The sanitizer now matches through JSON string
  escapes as it already did through invisible characters. In text that is
  not JSON, a redaction still covers at least what the text as written
  matches, so a literal `\n` or `\"` in a plain `.env` value cannot cut it
  short. In a line that parses as JSON, such as a stored tool result, a
  quoted `KEY=value` or `"KEY":"value"` value stops at its closing quote,
  and a value stops at an escaped line break, so the lines around it stay
  readable and the result stays valid JSON. An escaped tab stays part of the
  value, and so does a line break before the string's last line when that
  line is not a new `KEY=value`, `key: value` or `#` line. A secret that
  continues over more lines, or past an escaped quote, is redacted only up
  to that point. No redaction starts or ends inside an escape. An unquoted
  value at the very end of a string with no line break after it still
  redacts the rest of the result, as before. A quoted plain-text value with
  spaces, such as `DB_PASSWORD="two words"`, is now redacted whole instead
  of up to its first space. What counts as a key is unchanged (#1963,
  #1974).

## [3.3.2] - 2026-11-03

### Fixed

- Profile harvest, list and status read every current `profile/` page in the
  scope. The previous 200-row path-order cap dropped later categories from
  those views and made the harvester treat the unread pages as forgotten. The
  session-start digest, which runs on the first prompt of every session, reads
  up to 2,000 pages: far more than its byte budget can show, and still a
  bounded read (#1946, #1955).

- Cline 3.0.74 tool observations now classify ClineCore names (`read_files`,
  `run_commands`, `editor`, and the other built-ins) so they store as
  `tool file` / `tool non-file` with bounded output instead of `tool unknown`.
  Capture also reads the documented `preToolUse.toolName` / `parameters`
  envelope beside the CLI `tool_call` shape, and `[capture] ignore_paths`
  matches `read_files` `files[].path` and `run_commands` `commands`. A
  headless `cline -y` task still records no prompt: Cline seeds its first
  prompt without firing `UserPromptSubmit`, and `TaskStart` carries no task
  text (#1950, #1954).

- The generated OpenCode 2 plugin now retries a failed startup-context
  (`/handoff`) fetch at most three times per root session. It used to retry on
  every model request, and the `context` hook fires on each one, so a server
  slower than the 1 s fetch timeout received a new request, and kept a busy
  read worker, per model call. On a 3.3.0 server with a slow
  interrupted-session lookup this grew `serve` by a few blocked threads a
  minute until a restart (#1953).

- `mcp-bridge` no longer exits at once when it starts while the server is
  not listening yet. A stdio client does not relaunch a bridge that exited, so
  a client opened during a service restart lost its memory tools for the whole
  session. The bridge now retries a refused connection for up to 3 seconds,
  and when nothing answers it reports `could not reach the ai-memory server
  at <url>` (with any `user:pass@` stripped from the URL) and a pointer to
  check the server, instead of rmcp's
  `error sending request ... when send initialize request` under a bearer
  token hint that had nothing to do with it (#1947).

- Rule pages whose titles mix scripts no longer share one path. The rule
  slugger kept only a title's ASCII letters and digits, so `ACME 客户周报的
  格式与范围` and every other rule whose title shared the word `ACME` collapsed
  onto `_rules/acme.md`, and each consolidation of the later one superseded
  the earlier page. When the fold drops any letter or digit, the slug now
  carries an 8-hex digest of the title (the same mechanism as the
  `rule-<hex>` fallback): different titles keep different pages, a
  restatement keeps updating its own, and a pure-ASCII title keeps its old
  slug. A rule written before this change keeps its unsuffixed page: when
  the old path holds the same title, the restatement updates it there
  instead of forking a second live copy at the new path. Profile entry slugs take the same digest and now fold Latin
  diacritics like rule titles do; a statement with no ASCII at all names
  itself by digest instead of every such statement landing on `entry`. Two
  rules in one batch that still slug alike, such as two long titles
  truncating into one 60-char window, are renamed apart before the batch
  writes rather than the second silently superseding the first. And when
  a page's final path moves away from the path the model proposed, the
  rule routing and the rename above being the usual reasons, wikilinks in
  the same batch that target the proposed path are rewritten to the final
  path, so sibling pages no longer link to a page that never exists;
  same-project links are allowed to dangle, so no later pass repaired
  them (#1943).

- Full-text search now finds a page or observation that names a file with its
  directory (`crates/store/src/ops.rs`) when the query is the file name
  (`ops.rs`, `ops` or `src/ops.rs`). `/` is no longer an FTS token character,
  so a path splits into words like the rest of the text; `_` and `-` still keep
  identifiers whole. Both indexes rebuild once on upgrade (#1921).

- `serve` no longer exits at startup, on any platform, when the wiki git
  repository is owned by another account (libgit2 `code=Owner`, for example a
  data directory created from an elevated shell or with `sudo`), including
  while the OKF wiki migration is pending. Capture and search keep working, as
  `docs/windows.md` describes, and startup logs the owner failure at ERROR with
  the remedy; wiki commits keep failing until ownership is fixed (#1923).

- Consolidation now waits for an LLM provider's `Retry-After` hint before
  retrying after a rate limit or transient error, capped at 32 seconds, matching
  the policy used by bootstrap chunks (#1889), remote embedders (#1397) and the
  fallback chain (#1619). A rate-limited provider answering `429` with a hint
  longer than the fixed 2-second delay is no longer retried prematurely before
  its window has reset (#1928).

- The PowerShell hook bundle no longer follows HTTP redirects, matching the
  native hook client (#1818) and the generated TypeScript integrations
  (#1903). Behind an SSO gateway, proxy or captive portal that redirects to
  a login page, `Invoke-WebRequest`'s default of five hops treated the page's
  `200` as a delivery: the spool drain deleted the event, a `307` or `308`
  replayed the POST (and `Authorization`) to the redirect target, and a `302`
  body could be injected as a handoff. The bundle now sets
  `MaximumRedirection` to 0 and treats a non-2xx status as undelivered, so
  the event stays spooled and no handoff is injected (#1930).

- The thin CLI HTTP client no longer follows redirects, matching the native
  hook client (#1818) and `ai-memory auth` (`Policy::none()`). Behind an SSO
  gateway, proxy or captive portal, `reqwest::Client::new()` followed a 302
  to a login page: `ai-memory backup` wrote that HTML as the gzip tarball,
  JSON helpers parsed the page instead of reporting the 302, and a `307` or
  `308` replayed the request body to the `Location` origin. A 3xx now fails
  closed and the previous backup file is left in place; session finalization
  and backfill's explicit-server bearer resolution share the same client
  (#1932).

- `ai-memory setup`'s health probe, `ai-memory-wikisync` and
  `ai-memory-importer` no longer follow HTTP redirects either, completing the
  thin-client change above. A proxy or login portal answering `307` toward
  another origin's healthy `/healthz` made setup trust a server it never
  reached, and the companions' bearer reads and write POSTs were replayed to
  the `Location` origin. Each now reports the 3xx as a redirect it does not
  follow (#1932).

- Recorded failed Cursor tool calls as failures. Cursor's
  `postToolUseFailure` carries `error_message` and `failure_type`, not the
  `error` string ai-memory read, so a call that failed or timed out was stored
  as `outcome: unknown` with no text, and the session summary's failed count,
  the `## Failed tool calls` section and the handoff's `Last failed tool call`
  line all skipped it. Such a call now records `outcome: error` with Cursor's
  error message; a denied call keeps its message and stays `unknown`. The
  event was already wired, so no reinstall is needed (#1937).

- Kept `memory_patch_page` edits where their anchors point. An `add_section`
  listed before an append to the last section put the appended text under the
  new heading, and replacing a section while appending to its last nested
  section deleted that nested section and still reported success. Edits that
  land at the same place now apply in one order whatever the request order
  (text for an existing section, then `end_of_page`, then new sections), and an
  edit to any section inside a replaced one fails the batch as
  `overlapping_edits`. The durable-pages skill also told agents to use
  `append_to_section`, which the tool rejects; it now names `append` and its
  two targets (#1939).

- Kept real-time hook capture working after Claude Code `/clear` in an
  ID-selected managed run. The clear boundary links the new native session
  while preserving checkout, operator, project and lease checks; replaying an
  older session cannot move the run backward (#1936).

- An in-session `/resume` back to the conversation from before a `/clear` no
  longer stops capture in an ID-selected managed run. The clear relink above
  left the old native id refused for good, so Claude's `SessionStart` with
  `source: "resume"` was rejected and the resumed conversation went
  uncaptured. A resume now relinks the run to a native session its own
  workstream already held, under the same checkout, operator, project, lease
  and Write checks, and only when no other live run holds that session; a
  replayed `clear` still cannot move the run backward (#1936, #1944).

### Security

- `ai-memory-wikisync` now stages every file it replaces (exported pages,
  the export state file and the git `post-merge` hook) under an
  unpredictable name created exclusively, instead of a fixed staging name
  opened with `File::create` or a remove-then-create pair. In a
  destination shared with other accounts, a symlink planted at one of the
  old predictable staging names could make an apply overwrite a file of
  the planter's choosing, or win the narrow race those two writes left;
  planted symlinks are now neither followed nor raced.
  ([GHSA-jr85-7366-xrm2](https://github.com/akitaonrails/ai-memory/security/advisories/GHSA-jr85-7366-xrm2))

## [3.3.1] - 2026-11-01

### Fixed

- Hook spool batch drains no longer stop forever behind an event whose managed
  run permanently rejects its agent, owner, native session, checkout, or
  terminal state; that event is dropped and later entries continue. A lease
  lapse on an otherwise-valid active run stays retryable instead, so a later
  heartbeat can restore the lease and let the same event through (#1892).
- Cline capture-policy routing now reads canonical `workspaceRoots` and
  `taskId` fields as well as their legacy aliases, so allowlisted projects keep
  their lifecycle events and separate Cline tasks no longer collide (#1888).
- Removed numeric `format` annotations from strict OpenAI-shaped JSON Schemas,
  including nullable number and integer fields, while preserving string
  formats. OpenCode Go Muse rejected schemars' `float` hint before running the
  model, so every auto-improvement review failed with HTTP 400 (#1901).
- Appended the target JSON Schema to the system prompt during `openai-compat`
  tolerant structured completion fallback and direct tolerant mode, preventing
  models from omitting top-level object wrappers when `response_format` is
  unsupported or rejected (#1909).
- The generated OpenCode, OpenCode 2, OMP, Pi and OpenClaw integrations no
  longer follow HTTP redirects, matching the native hook client (#1818).
  Behind an SSO gateway, proxy or captive portal that redirects to a login
  page, the page's `200` counted as a delivery: the spool drain deleted
  spooled events and new ones were never spooled, the login page's HTML was
  injected as the session's handoff, and a `307` or `308` replayed event
  bodies to the redirect target. A redirect now fails the request like an
  unreachable server, so the event stays spooled and no handoff is injected.
  `ai-memory upgrade` refreshes installed integrations (#1902).
- `ai-memory-wikisync` no longer refuses a destination as "already being
  modified" right after its own run released it. On Unix a child forked by
  another thread inherits the lock until it calls `exec`, so the next run
  could see it still held; the acquire now retries for about half a second.
  A real concurrent run is still refused. This failed the companion's CI
  suite about one run in five (#1897).
- `ai-memory upgrade` on Windows now waits for a scanner to release the
  running or the freshly written binary before swapping them, instead of
  failing with "being used by another process". The swap retries that
  sharing violation for about eight seconds, as the wiki's atomic writes
  already did (#1895).
- Captured Claude Code tool failures. Claude Code fires `PostToolUseFailure`,
  not `PostToolUse`, when a tool fails, and ai-memory never wired that event
  for Claude Code, so failed commands, builds and test runs never reached
  capture, search, consolidation or the handoff. `install-hooks --agent
  claude-code`, `setup` and the marketplace plugin now wire it to the
  post-tool-use handler; the observation records `outcome: error` with the
  bounded error text (never the tool's arguments); the session page counts
  failed calls and quotes the newest one; the automatic handoff adds a `Last
  failed tool call` line; and the plugin no longer drops a failure when
  settings hooks wire only the success event. Re-run `ai-memory install-hooks
  --agent claude-code --apply` (or `ai-memory setup`) on an existing install.
  Grok Build CLI keeps its nine events (#1893).
- `bootstrap` now waits for a provider's `Retry-After` before retrying a
  chunk, capped at 32 s like the remote embedders (#1397). It retried after a
  fixed 2 s and gave up after three attempts, so a rate-limited hosted API
  (DeepSeek, OpenAI) failed the run while it was still asking the client to
  wait. Without a hint the fixed 2 s delay is unchanged (#1889).
- `GET /handoff` (the `session-start` hook) returns again on large projects.
  On a store without planner statistics, the unfinished-session recovery
  lookup walked every observation in the project and rescanned the project for
  each one, so the request never returned and left a server thread spinning.
  It now checks each of the project's sessions once through
  `idx_observations_session` and reads the project's handoffs once (#1879).
- A 2.x project is now adopted whichever checkout of its repository captures
  first. When a linked worktree (`git worktree add`) captured before the main
  checkout, the repository identity created a new project, every checkout then
  followed the identity there, and the 2.x project with its pages and sessions
  was orphaned. A worktree now claims the identity-less project named after its
  main checkout, as the main checkout would. The server reads the worktree's
  git metadata to find it; `docs/upgrading-to-3.0.md` covers a server that
  cannot read the checkout (#1880).
- Project search links now use the project's current stored name after
  resolving a canonical or legacy key. Results, breadcrumbs, and the scope
  selector stay on that project without renaming it (#1875).
- The CJK index backfill (V87) now also repairs a page or observation stored at
  rowid `i64::MIN`. Its exclusive initial cursor skipped that one valid SQLite
  rowid; the inclusive cursor now covers both rowid extremes (#1873).
- Bounded the SQLite read pool to four in-flight reads. Bursts of concurrent
  work now wait for a connection asynchronously instead of creating hundreds
  of blocking threads and long-lived read transactions that starve the server
  and hold back WAL checkpoints (#1866).
- Refreshed existing ai-memory-owned OpenCode, OpenCode 2, OMP, Pi, and
  OpenClaw generated TypeScript integrations during `ai-memory upgrade` using
  the newly installed binary's templates, while leaving absent and user-owned
  installs untouched (#1869).
- A Grok subagent's end no longer leaves a handoff. Grok runs each subagent
  in a session of its own whose `SessionEnd` carries `subagentType`, but only
  OpenCode and OMP subagent ends were kept off the baton, so the subagent's
  summary became the newest handoff and the parent session, which claims one
  on its next tool result, could receive it as a previous session's. The
  subagent's session is still closed and summarized (#1907).
- The web UI's root operator now sees every user's sessions in a project's
  Sessions, Agents and Token usage tabs, on each agent's page and on each
  session's page, and so do the `/api/v1` session list and observations
  routes. The dashboard counted every user's sessions while these drilldowns
  listed only root's own, so on a shared server most counted sessions could
  not be opened. Other users still see only their own sessions plus shared
  ones (#1867).

- `backfill --session <id>` now finds an explicitly named native session beyond
  the newest 200-session listing, instead of reporting a successful empty import.
  Exact lookups retain the adapter's checkout and top-level-session checks;
  automatic enumeration remains bounded (#1874).
- `ai-memory-importer` reruns recognise pages longer than 12,000 characters
  again. Since 3.3.0 `memory_read_page` cuts a body at 12,000 characters
  unless asked for more, and the importer never asked, so a document rerun,
  or a vault or export rerun or resume, compared the planned body with a cut
  one and refused the page as one it did not write. It now asks for the
  64,000-character ceiling; a page longer than that cannot be compared, and
  its rerun fails with that reason instead (#1910).
- Excluded Codex's generated approval-review transcripts and background
  suggestion prompts from transcript backfill and profile harvesting, and
  kept a hand-reworded profile page attached to its ledger topic even when a
  public page write drops the harvester metadata, preventing `-2` duplicates
  (#1863).
- Matched Claude Code's UTF-16 project-folder encoding for astral characters
  and its hashed 200-character limit, so transcript discovery and token-usage
  backfill find sessions from emoji and very long checkout paths (#1864).
- Claude Code backfill-close now finds transcripts for project paths that
  contain dots, underscores, spaces, or non-ASCII characters, so an abandoned
  session's token usage is retained when its synthetic `session-end` is
  captured (#1858).
- Kept the trailing `#` of `memory_patch_page` headings such as `## C#`
  unless a space or tab comes before it, as CommonMark does. They were
  listed and matched without it, so naming one as written failed, `## C`
  and `## C#` collided, and `add_section` wrote `## F` for `## F#` (#1859).
- Documented four keys added in 3.3.0 that the shipped `config.default.toml`
  and `docs/config-properties.md` left out: `rerank_timeout_secs`,
  `[run] exit_prompt`, `[query_answer] max_context_tokens` and
  `[auto_improve.eval] builtin` (#1861).
- Captured Gemini CLI tool calls with the same `tool <family>` title and body
  as Claude Code's: the tool family, the outcome and the result. Gemini CLI
  was missing from the closed tool-payload lists, so every `BeforeTool` and
  `AfterTool` event was stored with the event kind as its title and an empty
  body, and `[ingest] record_tool_names` never named a Gemini call. The body
  keeps the model's `llmContent` (or the error message) and the outcome comes
  from `tool_response.error`; `returnDisplay`, which for an edit holds both
  whole versions of the file, is not stored (#1904).

## [3.3.0] - 2026-10-29

### Added

- Added `[ingest] record_tool_names` (`AI_MEMORY_INGEST__RECORD_TOOL_NAMES`),
  off by default. When it is on, each tool call keeps its own name, so a
  Claude Code shell call is stored as `tool non-file: Bash` instead of
  `tool non-file`. A `Skill` call also keeps the skill it ran, and an `Agent`
  call keeps its subagent type. Session pages count calls by name and
  handoffs list them by name. Only short identifiers are kept, never a tool's
  arguments, and a call that a capture policy reduced to metadata stays
  unnamed (#1851).

- `global_scope_hits` now include their workspace, project, and global scope,
  and `memory_read_page` accepts `scope: "global"`. Supplemental global search
  results can therefore be read directly without risking a same-path lookup in
  the caller's active project (#1802).

- Added `--project-id` to managed launches and checkout-local discovery to
  recover populated legacy name collisions without moving or merging history.
  An interactive launch offers authorized project choices and remembers the
  selection for that server and checkout. Resumes reuse the binding, and
  ID-selected runs keep startup context and hook capture in the selected scope
  after checking current access, run ownership and native session identity.
  Existing name selectors and legacy runs retain their behavior (#1833).

- Added `ai-memory run --no-exit-prompt`, `[run] exit_prompt = false`, and
  `AI_MEMORY_RUN_EXIT_PROMPT=false` to skip the switch/rerun menu after a
  successful interactive session. The menu remains enabled by default (#1776).

- `ai-memory merge-project --workspace <w> --from <source> --into <target>`
  losslessly joins two project identities inside one workspace. Its default is
  an exact dry run; `--confirm` re-stamps page history, sessions, observations,
  handoffs, embeddings and managed workstreams in one writer transaction, then
  removes the source project. Same-path pages get a new target version that
  appends the source body behind an `ai-memory:merged-from` marker while both
  prior histories remain restorable. The target frontmatter wins, a one-sided
  expiry is removed, and the combined page is flagged stale for consolidation.
  `restore-page --page-id <uuid>` restores either retained history even after
  the source identity is removed. Open sessions and live managed runs refuse
  the merge (#1645).

- `audit-contamination` now reports projects in one workspace whose names
  collide after Unicode compatibility decomposition, case folding, and
  removal of non-spacing marks. Findings distinguish case from accent
  differences and include page/session counts plus last activity (#1645).

- Cross-project messages can carry an optional epistemic `nature` (`unknown`,
  `measured`, `reported`, or `inferred`) and bounded supporting `evidence`.
  The server refuses a `measured` send without non-empty evidence; existing
  messages and callers remain `unknown` by default (#1428).

- Added `memory_patch_page` for atomic, heading-anchored edits to an existing
  Markdown page without re-emitting its body or metadata. It requires the
  page's current `page_id`; section replacement additionally requires the
  bounded SHA-256 token returned by `memory_read_page`. Missing, duplicate or
  fenced-code headings, stale tokens, conflicting edits, failed admission and
  concurrent writes leave the page unchanged. The typed TypeScript client
  exposes the same contract as `pages.patch` (#1697).

- Added an offline `ai-memory-eval abstention` benchmark with versioned
  clean-room answerable, hard-negative, conflicting, partial and
  missing-channel fixtures; raw lexical/score/density/belief signals;
  FSR/FAR/coverage threshold sweeps with undefined denominators preserved;
  optional reuse of pinned LongMemEval `*_abs` cases; and optional structured
  LLM answerability through the existing QA provider path. Conflicting and
  partial cases remain separate from binary ground truth, no threshold is
  presented as calibrated, and production runtime behavior is unchanged.
  The retrieval evaluator now also parses production's structured
  `{text,citations}` answer shape instead of a stale string (#1717).

- Added `[briefing] inject_on_subagent_start` to `.ai-memory.toml`. A project
  that sets it hands each `claude-code` subagent the project brief when the
  subagent starts: the same pinned, `_rules/` and `_slots/` brief that
  `inject_on_session_start` adds at session start, kept within `max_chars` and
  within the 10,000-character limit of that agent's hook context. The hook
  reads it from a new read-only `GET /brief`, which resolves and authorizes the
  project as `/handoff` does but never reads or claims a handoff, so a subagent
  cannot take its parent session's baton. A server without the route answers
  404 and the subagent starts as before. The native hook and the
  `hooks/claude-code` shell and PowerShell scripts deliver it, and every marker
  parser treats the key as a settings boundary. It is off by default (#1715).

- Added an optional `[query_answer] max_context_tokens` admission budget for
  answer synthesis. It preserves retrieval hits, reports omitted or clipped
  evidence, prioritizes known newer corrections, prefers whole snippets and
  clips only complete trailing sentences or statements into leftover space. It
  skips the model when no meaningful evidence fits. The default
  remains disabled (#1684).

- `GET /admin/status` and `ai-memory status --json` now carry a
  `consolidation` block: the queue counts plus up to 20 `failed_sessions`
  (`session_id`, `attempts`, `failed_at_us`, scrubbed `last_error`), newest
  first. A consolidation run that gives up after its retries now has a
  machine-readable record with the session ids needed to re-run it, instead of
  only a journal line and the `/health` panel's count — which also resets with
  the process. The web health panel's own view stays counts-only, and an older
  server's status shape is unchanged (#1692).

- Added the bundled `coding-v1` retrieval-evaluation corpus for offline checks
  of decision rationale, resolved-error causes, correction evidence, and late
  session details. It reuses the existing scorer and A/B reports; it measures
  evidence retrieval, not semantic answer correctness or handoff behavior (#1686).

- `[auto_improve.eval] builtin = "structure"` runs the eval gate's structural
  checks in process, so the gate needs no interpreter, no scorer script inside
  the container and no timeout to hit. It checks an H1, an upper-case
  `TODO`/`TBD` placeholder (a hard failure), a `##` section and a list of steps
  for `procedures/`, and text beyond the heading within 2,400 characters for
  `_rules/` — never a section name or a wording, so the wiki's language does
  not matter. `eval_results` records `checker_name = "builtin:structure"`.
  `builtin` and `command` are mutually exclusive; `command` is unchanged for
  project-specific scorers (#1638).

- `ai-memory llm-test --server` probes the server's own configured provider
  instead of building one from the caller's environment, through a new
  root-only `POST /admin/llm-test`. The retry hint that `status` and the health
  panel print now names it: with the server in a container or on another host
  its keys exist only there, so the old client-side hint failed with "no API
  key" or a provider `400` while the server was healthy. The probe runs one
  fixed short prompt, reports provider, model, latency and the error class, and
  scrubs the provider's message before printing it (#1639).

- Added `[handoff] deliver_on_session_start = false` to `.ai-memory.toml`. A
  project that sets it no longer gets its handoff, or the continuity notice, at
  session start; the handoff is still created when the session ends and stays
  open for `memory_handoff_accept`. The native hook, the shell and PowerShell
  scripts and the generated TypeScript integrations send `handoff=0` only when
  the value is explicitly falsy (#1621).

- Added first-party Qoder CLI/IDE lifecycle and MCP support. Both installers
  merge into `~/.qoder/settings.json`: `install-mcp --client qoder` writes a
  sessionless stdio bridge, while `install-hooks --agent qoder` registers the
  eight documented memory-bearing events as native commands. Session start
  delivers a pending handoff through `hookSpecificOutput.additionalContext`,
  prompt/tool capture uses Qoder's Claude-shaped payloads, and a missing hook
  `cwd` falls back only to `QODER_PROJECT_DIR`. Setup detects `~/.qoder`,
  uninstall removes both entries, and agent backups include its settings and
  shared AGENTS-compatible skills/instructions (#1611).

- Profile writes now return `digest_warning` when the selected summary,
  abstract, or prose statement exceeds the 240-byte session-start digest
  limit. The write still succeeds, but its author can shorten the summary
  instead of discovering the truncation only in a later session (#1609).

- Added project routing for the named profiles of a multiplexing Hermes
  gateway. The gateway exports only the default profile's `terminal.cwd`, so
  every other profile's events used to fall back to the gateway's own working
  directory and all its bots landed in one project. A gateway event of a named
  profile now routes by an `.ai-memory.toml` placed in that profile's Hermes
  home (`~/.hermes/profiles/<name>`, or under the gateway's `HERMES_HOME`), and
  that marker's capture exclusions and server profile apply. A profile without
  such a marker keeps the old behavior. The profile name is checked against
  Hermes' profile-id pattern before it is used as a path (#1597).

- Added Hermes Agent hook consent to `ai-memory doctor`. Hermes runs a shell
  hook only when that exact command is approved in the home's
  `shell-hooks-allowlist.json`, and each profile under
  `~/.hermes/profiles/<name>` keeps its own allowlist. A profile with the
  ai-memory hooks in `config.yaml` but no approvals captured nothing, and its
  gateway only logged `not allowlisted — skipped` for each event. `doctor` now
  reads the root home and every profile, reports which ai-memory hook events
  each one wires, and warns about every profile whose events are not
  allowlisted (unless `hooks_auto_accept` is on), with the `hermes -p <name>
  --accept-hooks` command that approves them. The JSON output gains a `hermes`
  array. It never writes either file and never prints the hook commands,
  which can embed a bearer token (#1598).

- Added `AI_MEMORY_RERANK_TIMEOUT_SECS` (`rerank_timeout_secs` in
  `config.toml`) to set the `memory_query` reranker budget, which was fixed at
  20 seconds. The default stays 20 and zero is rejected at startup. A hosted
  provider behind an LLM fallback chain can spend the whole fixed budget on one
  slow 503 before the next candidate answers, and every such query then keeps
  its pre-rerank order. ([#1614](https://github.com/akitaonrails/ai-memory/issues/1614))

- `ai-memory status` now shows the client's version next to the server's: a
  `ai-memory X (client)` line under `ai-memory X (server)`, and `version` in
  the JSON `client` object. In a split install (native client and hooks, the
  server in a container or on another host) the two drift apart when only one
  side is upgraded, and nothing showed it. When they differ in major version,
  the text report adds a warning to upgrade the older side (#1644).

- Added editing for queued messages in the web inbox. Edit takes a message that
  is still waiting out of the queue, so no agent can collect it, and opens an
  inline editor. Saving puts the new text back at the message's original place
  in the queue, after the usual sanitizer, size caps and `message_send`
  admission. Discarding returns it unchanged. A held message shows as Editing,
  with a count above the list and a way back into the editor. Editing needs
  write access to the mailbox project and to the project the message came from,
  and a message an agent already collected cannot be edited. Held messages use a
  new `editing` state (migration V95) that no claim path selects (#1832).

- Added server-side response investigation to the project dashboard. Responses
  can be filtered by UTC period, exact model, harness, session, turn and tool,
  with complete pagination, filtered token totals and bounded native turn and
  tool provenance. The context lives in extra `token_calls` columns and a
  `token_call_tools` table (migration V94). A response from an older hook keeps
  its provenance unknown instead of guessed. Filters apply after project
  authorization and the session-owner check and before counting, ranking and
  pagination (#1830).

- Added version-specific knowledge evidence to the page and project views:
  readable source links, declared contradictions, expiration context and an
  on-page recall recomputation that reuses the original search filters (#1830).

- Added caller-aware installation states and next steps to feature guides and
  the authenticated `/api/v1/docs/features/status` reference. They
  separate effective settings from client facts the server cannot know, and
  administrative settings are masked for callers without admin rights (#1830).

- Replaced the static Inbox label with live, access-filtered pending counts and
  project links throughout the web navigation. Counts are grouped by workspace
  and project, hide restricted projects, never consume mail, and link to the
  pending-only mailbox of the project that has mail. Received inboxes open on
  pending messages, with older queued requests behind collected history, and the
  composer shows the current project explicitly (#1830).

- Added bundled product documentation to the web UI and the API. The guides and
  release notes are compiled into the binary and served at `/web/docs`,
  `/web/docs/changelog` and `/web/docs/{id}` (a `.md` suffix returns the
  Markdown). They include searchable feature activation guides, per-release
  changelogs, and authenticated `/api/v1/docs` JSON and Markdown references for
  agents. No network access or LLM is needed, and the pages describe shipped
  capabilities without exposing the running server's configuration or
  credentials. The source-built Docker image now copies `CHANGELOG.md` for this
  (#1829).

- Organized project pages into accessible tabs showing one section at a time: Overview,
  Agents, Token usage, Sessions and Knowledge. The selected tab is kept in the
  URL (`?tab=agents`), which keeps reload, shared links and browser history in
  sync, and the tabs support Left, Right, Home and End. Existing
  `#agents`-style section bookmarks still open the matching tab (#1829).

- Updated the browser inbox composer to default To project to the source
  project and list only harnesses with captured sessions in the destination
  workspace and project. It resets a stale recipient when a project changes,
  and it disables sending, with an explanation, for a project that has no
  registered agent (#1829).

- Redesigned the responsive web dashboard. It has persistent workspace
  navigation, searchable project cards, per-agent consumption and coverage, and
  session drilldowns that show the token totals recorded for each agent (#1828).

- Added a browser inbox at `/web/inbox`. It lists received and sent mail
  without consuming it. A caller with write access to both the source and the
  destination project can also queue a message for a registered harness of that
  project. The text goes through the configured sanitizer and admission before
  the single writer, and the browser never claims mail or starts an agent.
  Messages can now be addressed to one harness (`to_agent`, migration V93).
  `memory_message_pop` and `ai-memory message pop` take an optional `agent`,
  and only that harness can claim the message, even by id. Existing shared mail
  (`to_agent = NULL`) behaves as before. A claim from a session-aware client
  whose routing metadata arrives before its session start was persisted is no
  longer refused. A browser session opened with the legacy read-only login can
  send with an explicit write token supplied for that one request and cleared
  right after, with no browser persistence (#1828).

- Added live, deduplicated response token accounting for Claude Code and Codex.
  Updated native hooks to send measured response usage on `post-tool-use`,
  `stop`, `pre-compact` and `session-end`, keeping open-session totals current
  rather than waiting for session end. Each response is stored once by its
  native identity in a new `token_calls` ledger (V92). A partial or replayed
  delivery raises the stored counters column by column and never adds the same
  response twice. Live extraction reads a bounded 4 MiB transcript tail and
  reports at most 256 responses per event. Fresh input excludes cache reads, so
  Codex, whose reports included cached input, is normalized once during the
  upgrade. The project page has a Token usage panel listing the fifty largest
  captured responses. It flags contexts of at least 100,000 tokens, outputs of
  at least 20,000 tokens and responses above three times the project average.
  Only counters, response identities and model names are kept, and project
  authorization and session-owner filters apply before ranking or aggregation
  (#1811).

- Added Light, Dark and System theme controls to the web UI. The choice is
  stored in the browser and System follows the operating system. Tailwind's
  dark variant now uses the `dark` class instead of the media query, so a
  manual choice overrides the system setting (#1811).

- Added a memory dashboard to the read-only web home, using sanitized data:
  projects, sessions, sanitized capture events, compiled pages, open-session
  continuity signals and last activity. Project cards separate captured work
  from compiled pages, so an active hook no longer looks empty just because
  its sessions have not ended (#1803).

- Added dashboard hook-health counters for accepted, policy-dropped,
  capacity-shed and rate-limited events. They count events since the process
  started, and prompt, command, path and payload data is neither persisted nor
  rendered (#1803).

- Added agent CLI attribution to the project overview to show which harnesses
  produced a project's memory. The stats card has an "Agents" badge row with session counts per
  harness, and each Recent Activity entry shows the harness whose session last
  contributed evidence to that page version. Both are best effort: a page or
  project with no session evidence shows no badge (#1803).

- Added per-session token accounting. At `session-end` the native hook (Claude Code
  and Codex) reads the harness's own transcript and reports cumulative input,
  output, cache-write and cache-read totals. It scans Claude Code's JSONL in
  full and reads only the tail of Codex's rollout file, since both can reach
  hundreds of MB. The server stores the totals with a `MAX(existing, reported)`
  upsert, so a replayed or out-of-order delivery never lowers a total. The
  project overview page shows a "Tokens" total in the stats card and a Sessions
  table (agent, start, duration, events, tokens) with the 20 most recent
  sessions. A session whose harness never reported usage, an unsupported
  harness or an older client shows no number, never a zero (#1803).

- Added recovery of usage and closure for sessions missing a graceful
  `session-end`, which previously stayed open without tokens. This usually
  happens when a paid quota runs out mid-task and the operator switches agents. When a new session
  starts in the same scope and finds one quiet for at least 15 minutes, the
  client looks for the old session's own transcript (Claude Code and Codex),
  reports its usage and closes it with a normal synthetic `session-end`. That
  is safe if the old session turns out to be live, because a later real
  `session-end` with more work runs the full end path again. A second, more
  conservative scheduled sweep closes sessions nobody continues anywhere,
  after 48 hours without activity in any scope, so `open_session_count` stops
  growing. It attaches no usage and starts no consolidation, because the
  server cannot read a client's transcript outside a live hook request (#1803).

- Added optional `max_chars` to `memory_read_page` (default 12000,
  minimum 500, maximum 64000). It caps the returned body with the same visible
  truncation marker as `memory_read_session_observations`. The response always
  includes `truncated` and `total_chars`, which report whether the body was cut
  and its full size (#1827).

### Changed

- `memory_lint` now reports embedding-band pairs as
  `similarity_candidate` instead of `contradiction`, and no longer infers that
  a newer page supersedes an older one from timestamps alone. Explicit
  `contradicts` edges remain `contradiction` findings (#1685).

- `move-project` now refuses the **copy+purge merge** — the path taken when the
  destination workspace already holds a project of the same name — unless
  `--allow-lossy-merge` is passed as well as `--confirm`. That path keeps only
  the source's latest pages and deletes the project with its sessions,
  observations, handoffs and older page versions, which `--confirm` written for
  "move this project" did not say; the refusal answers `409` with the counts it
  would discard. A true-move (fresh destination, everything preserved) is
  unchanged, and `merge-workspace`, whose command already says merge, keeps
  working without the extra flag (#1713).

- `memory_install_self_routing(compact: true)` and `ai-memory
  install-instructions --compact` now return a block that is actually compact:
  2.1 KB instead of 5.9 KB, close to the 7.9 KB full block it was supposed to
  replace. It keeps the rules a session needs without reading anything else
  (scope selection for session-aware and static clients, managed-run resume,
  capture, the untrusted-memory trust rule, and where rules belong) and points
  at the installed `ai-memory-*` Agent Skills for the rest, which it already
  required to be installed (#1672).

- When the native session linked to a workstream is missing from its store,
  an interactive `ai-memory run <harness>` now also names the newest session
  this checkout still holds for that harness and the native selector that
  resumes it, such as `resume <id>` for Codex. The launch still starts fresh
  as before; running the same command again with that selector right after
  the harness name links that session instead (#1654).

- Managed-workstream startup packets now render completed tool calls and
  results as compact provenance stubs instead of spending the 30,000-character
  resume budget on raw command output or generated file content. Conversation,
  checkpoints, compactions, and annotations remain inline; the complete
  sanitized tool evidence stays searchable in the ledger (#1607).

- The LLM fallback chain now logs its own events. A transient candidate
  failure logs a warning with that candidate's provider, model, chain
  position, error class, HTTP status and cooldown, and an info line records
  each change of the answering candidate. Before, the chain logged nothing,
  and callers such as the reranker named only the first candidate, so a log
  could blame the primary for a timeout another candidate caused. Response
  bodies are never logged (#1628).

- Reduced the default output of `memory_read_session_observations`: `limit`
  from 50 to 20 and `body_max_chars` from 4000 to 1000. Callers can still raise
  them to the unchanged ceilings of 200 and 16384. The smaller response reduces
  token costs for routine "what did this session do" lookups. Updated the
  retrieval skill with an `order="desc"` recipe using a narrow `kinds` filter
  and small `limit` and `body_max_chars` values to avoid reading the whole
  session (#1827).

### Fixed

- Retried an OpenCode version probe briefly when the executable is temporarily
  busy, covering both an updater replacing the binary and a just-written
  launcher under parallel load instead of failing the managed launch.

- Fixed live response capture after transcript gaps. Bounded batches now resume
  from durable enqueue checkpoints, including across hook processes and
  transcript read windows (#1830).

- Fixed response search, signal filtering and recent ordering so they query all
  authorized calls before pagination. Response pages are independent, and
  session detail pages refresh usage live (#1830).

- Updated scoped session reads to treat substantive work after an old end as a
  resumed session, matching the activity feed while preserving persisted
  lifecycle watermarks. Completed-only listings exclude those resumed sessions (#1830).

- Moved token model label sanitization before truncation to prevent the size
  limit from exposing a prefix of private text (#1830).

- Updated release selection on the changelog page to load notes immediately
  and keep the URL, outline and Markdown reference in sync. The form still submits
  without JavaScript (#1830).

- Added a read-only recovery snapshot at agent startup when the previous
  substantive session in the project ended without a `SessionEnd` (quota
  exhaustion, a killed process, a machine restart). The snapshot is built on
  demand from at most 64 sanitized observations and capped at 6,000
  characters, so no rolling copy of the transcript exists. It is scoped to the
  project and owner, leaves out the receiving session, keeps the
  untrusted-memory boundary, and never closes or claims the source, which may
  be a legitimate parallel agent. It skips work a handoff already covers and
  never mixes another live session's transcript into a delivered handoff.
  Normal single-use handoffs and managed workstream packets are unchanged
  (#1803).

- Excluded Claude Code's synthetic cross-session messages and plugin-submitted
  prompts from cross-project profile harvesting, and removed a leading
  side-agent quote while retaining the user's words after it. Generated text
  can no longer become a standing preference attributed to the user (#1855).

- Serialized mutating wikisync runs per destination across their full
  read/plan/write lifecycle, so overlapping exports no longer race on the
  shared state temporary file or apply plans from the same baseline (#1847).

- Bounded the wiki append-versus-commit concurrency regression so filesystem
  scheduling cannot turn its background writers into an unbounded fsync
  workload on macOS, while every round still contends with a commit (#1850).

- Fixed false command timeouts in the macOS menu app when CLI output or
  diagnostics exceeded a pipe buffer (#1845).

- Fixed the macOS menu app's LaunchAgent installation and restart checks for
  app and home-directory paths containing XML characters such as `&` (#1844).

- OpenCode 1.x `task` subagents no longer claim the pending handoff or leave
  one behind. OpenCode runs each subagent in a child session, which the
  generated plugin took for a top-level one: the subagent's first model call
  claimed the newest open handoff in the checkout, and the end the plugin
  posts for it when OpenCode exits carried no subagent marker, so the user's
  next session got the subagent's handoff instead of the top-level session's.
  The plugin now records a child session's parent from OpenCode's session
  events, skips the claim for it and marks its end on every close path, a
  subagent the task tool resumes by `task_id` included (#1842).

- Preserved `title:` and `body:` filters inside parenthesized CJK searches,
  so grouped queries no longer include matches from other columns (#1846).

- Made `auth login --timeout-secs` stop device-authorization polling requests
  and waits at the deadline for OpenAI OAuth, GitHub Copilot and OIDC device
  login. Late polling results no longer reach credential storage; provider
  intervals and `slow_down` backoff are preserved. OpenAI's subsequent exchange
  of an authorized code keeps its own HTTP request timeout (#1848).

## [3.2.10] - 2026-10-29

### Changed

- Documented the settings that `config.default.toml` had left out, and added
  `docs/config-properties.md`, a reference table of every key `config.toml`
  accepts with its default, environment variable and purpose. The template now
  describes the `llm_*` keys (including `llm_compat_strict` and
  `[[llm_fallbacks]]`), the embedding endpoint and prefix keys,
  `tcp_keepalive_secs`, `base_path`, `release_base_url`, `cors_allow_origins`,
  `consolidate_on_session_end`, `backfill_on_start`, `run_autowire`,
  `claude_true_yolo`, the `contradiction_band_*` keys, and the `[run]`,
  `[hook_spool]`, `[handoff]`, `[maintenance]`, `[dream]`, `[retrieval]`,
  `[search.fts]`, `[profile]` and `[[admission_webhooks]]` sections. It also
  lists the remaining keys of `[decay]` (including `[decay.half_life_days]`),
  `[consolidation]`, `[auto_improve]`, `[auto_scope]` and `[auth]`, and the
  `[auto_improve.scheduler.experience_entropy_filter]` table. The new entries
  are all commented examples, and keys with a built-in default show that
  default. `AGENTS.md` now requires a new config key to land in both files.

### Fixed

- Made the per-session auto-improve reviewer, the cross-session experience
  pass, the dream merge and the lint contradiction pass write their prose in
  the dominant natural language of their input, as the consolidation prompts
  already did. Their English-only system prompts gave no language rule, so
  sessions held in Portuguese could still produce English `gotchas/`,
  `decisions/` and `concepts/` pages and English lint findings. Code,
  identifiers, paths, patch anchors, evidence quotes, JSON keys and enum
  values stay verbatim (#1839).
- Pinned `zip` 8.6 to upstream's official security-backport commit for
  GHSA-m665-v7pm-7grj. Candle still requires the yanked 8.x line, so the
  immutable backport keeps fresh builds resolvable while adding the header
  consistency hardening shipped in `zip` 9.0.5.
- Updated `libz-sys` to 1.1.31 so its build probe no longer records the build
  environment, including possible secrets, in Cargo target artifacts
  (RUSTSEC-2026-0418).
- Imported every Claude transcript left behind by `/clear`, oldest first,
  before finalizing the managed run on the newest session. Pre-clear turns now
  retain their native-session provenance instead of disappearing from the
  workstream ledger (#1797).
- Kept purge-session tombstones out of automatic hollow-project cleanup, so
  an old otherwise-empty project cannot lose replay protection immediately
  after its session is purged (GHSA-pphw-hm98-3wh4).
- Made Crush transcript cursors revision-aware within their one-second native
  timestamp bucket. Same-second inserts and edits are now imported exactly
  once, while captured recovery endpoints still exclude later revisions
  (#1813).
- Made TypeScript SDK capability initialization client-owned with independently
  cancellable waits, so one caller cannot abort another caller's shared probe
  and a later caller observes its own cancellation promptly (#1815).
- Initialized MCP sessions in the document and agentmemory importer routes,
  retaining validated session IDs and sending `notifications/initialized`, so
  conditional imports work with both stateless and `--http-stateful` servers
  (#1836).
- Explicit `ai-memory run --fresh claude` launches now expose the previously
  linked Claude session through `AI_MEMORY_PREVIOUS_SESSION_HISTORY`, including
  when the two sessions live under different Claude config homes (#1789).
- Replaced the misleading hook-refresh-only warning after a linked Codex run
  fails to acknowledge context with a `/new`-specific ownership warning. The
  wrapper does not adopt the unlinked thread because Codex supplies no trusted
  parent relationship (#1788).

- Sorted recent page lists by timestamp rather than RFC3339 text, so updates
  with different fractional-second precision appear in chronological order
  in the legacy recent API, project activity, folder previews and namespace
  listings. Kept title-sort and equal-timestamp path tie-breaks (#1247).

- Fixed `restore` replacing live data when a backup without `config.toml`
  contains API keys that the configured pepper cannot verify. It now refuses
  before the swap, preserving the live wiki, database and config, and names
  the original configuration as the remedy (#1495).

- Preserved explicit DOCX/PPTX line breaks and DOCX tabs in document imports
  when XML uses paired tags, including formatted PowerPoint breaks in slides
  and speaker notes. DOCX carriage returns now also keep adjacent text runs
  on separate lines instead of joining their words. Paragraph tab-stop
  definitions no longer insert spurious tabs into the extracted text (#1786).

- Kept a wiki-sync server page when its repository file was recreated after
  the sync planned a deletion. `sync --propagate-deletes --apply` now rechecks
  local absence before sending the delete, preserves the page's baseline and
  reports the changed file for the next sync, including with `--prefer repo`
  (#1787).
- Transcript imports (`backfill`, the `run` ledger, `recover`) now drop Codex
  memory-writing agent runs by the same signals the live hook uses: the
  checkout cwd, an event's recorded cwd, or a Codex user prompt that opens
  with `## Memory Writing Agent`. A custom `CODEX_HOME` whose last path
  component is not `.codex` previously reimported those sessions (#1790).
- Admission webhook HTTP requests now follow redirects only within the
  configured `scheme://host:port` origin (up to 10 hops) and fail on
  cross-origin redirects without forwarding page payloads or applying foreign
  response mutations, surfacing the redirect refusal cause in logs and
  `reject`-policy errors (#1794).
- `ai-memory project access` and `ai-memory project grants` now refuse empty
  or whitespace-only `--workspace`, `--project`, and (for access) `--mode`
  values before sending any request to the server. These commands take
  required names and never call `resolve_scope`, so the #1774 choke point
  did not cover them (#1791).
- `ai-memory user grant` and `ai-memory user revoke` now refuse empty or
  whitespace-only `--user`, `--workspace`, `--project`, and (for grant)
  `--level` values before sending any request to the server. These commands
  take required names and never call `resolve_scope`, so the #1774 choke
  point did not cover them (#1792).
- Stopped the lifecycle relay from treating an oversized HTTP response as a
  transport failure and immediately resending its batch. A response beyond the
  64 KiB acknowledgement cap now retains its HTTP status, stops the flush, and
  keeps unacknowledged events pending, including on HTTP 429 backpressure (#1799).
- Decoded WebVTT cue character references before document-import sanitization,
  preserving literal escaped tags and applying the existing text-size limit
  to the decoded text. SRT extraction is unchanged (#1800).
- Preserved native OIDC hook-spool entries when the POSIX or PowerShell script
  bundle drained the shared queue. Scripts now leave those entries for native
  credential resolution instead of posting them anonymously and retiring them
  on a 2xx or 401 response; static, anonymous and legacy entries still drain
  normally (#1801).
- Refused backup restores with a missing or invalid gzip trailer before
  replacing live data, even when all tar entries were readable (#1805).
- Kept separate pre-migration archives when installations share a backup
  destination and start in the same second, instead of overwriting an
  existing installation's snapshot (#1806).
- Restored the previous wiki file when `restore-page` could not commit its
  SQLite update, including a rejected case-colliding historical path. Restores
  now share the page writer's lock through conformance, file replacement and
  indexing so a concurrent write to that same path cannot leave disk and
  SQLite disagreeing (#1807).
- Kept concurrent page edits current during opt-in cold-cluster dedup and dream
  merges. Each write batch now skips if a selected source version changed,
  preserving the newer body, tier and pin along with unchanged peers (#1808).
- Dropping the final store writer handle now finishes when its command queue
  is full. Accepted writes still drain before the writer thread exits, including
  when callers have cancelled their waits (#1809).

- Scheduled empty-project cleanup now preserves projects that have sent or
  received agent messages, including claimed/cancelled history, so it cannot
  silently delete their inbox/outbox through a project cascade (#1810).

- Fixed `server add` rejecting valid inline tables in `servers.toml`, including
  token rotations and URL changes. Updates now accept the same table forms as
  reads and removal, preserving registered roots and other profiles (#1812).
- Kept OpenCode V1 failed tool results in the managed workstream ledger,
  including their visible error text and error status, instead of importing
  only the call and silently dropping the failure reason (#1814).
- Initialized the TypeScript SDK's MCP session before the first `callTool`,
  fixing HTTP 422 responses with `--http-stateful`. Raw calls still skip
  schema checks, and later wrapped calls reuse the session (#1816).
- Preserved literal reasoning tags and their contents inside structured JSON
  strings when parsing OpenAI-compatible tolerant replies and Anthropic text
  replies. Reasoning blocks outside the JSON are still removed, including
  when a strict OpenAI-compatible request falls back to tolerant parsing (#1817).
- Disabled HTTP redirect following on the native hook client (`build_client`)
  so 3xx responses from SSO gateways, captive portals, or proxies fail closed
  instead of following to a 200 OK login page, which dropped spooled hook events
  and injected login HTML into agent handoff context (#1818).
- Supported singular units (`day`, `week`, `month`) and weeks in
  `parse_since_to_epoch` for git commit filtering during consolidation
  bootstrapping, trimmed surrounding whitespace, rejected negative intervals,
  and used checked arithmetic to prevent integer overflow panics (#1820).
- Kept OpenCode 2 failed tool results in the managed workstream ledger,
  including their visible error text and error status, instead of importing
  only the call and recording a status-error loss (#1823).
- Imported OpenCode 2 compaction session messages into the managed workstream
  ledger (`summary`, or `error.message` on a failed compaction) instead of
  dropping them with no event and no loss (#1824).
- `memory_query(global=false)` now overrides a project's
  `[recall] default_global` marker and uses the resolved project's normal
  search. Previously the explicit opt-out still returned cross-project
  `global_hits` and disabled project-only query options (#1835).
- Honored `base_path` from `config.toml` when mounting the HTTP server, so
  thin clients and the web UI use the same prefix. Explicit flag and environment
  overrides, including an empty value to serve at the root, kept their precedence (#1837).
- Refused empty and whitespace-only `--workspace` and `--project` flags at the
  shared CLI scope-resolution choke point (`resolve_scope`,
  `resolve_scope_noting_marker_project`, `resolve_scope_with_marker`, and
  `resolve_workspace`) so an unset shell variable (`--project "$UNSET"`) or
  blank value fails closed across all scoped CLI subcommands instead of
  silently falling back to the current directory's scope or forwarding a
  whitespace name (#1774).
- OMP subagent sessions (the task tool, eval `agent()`, `/tan` clones) no
  longer claim the pending handoff or leave one behind. OMP runs them inside
  the parent's process and loads the extension into each, so a subagent's
  first prompt claimed the newest open handoff in the checkout and its end left
  a sub-task handoff for the next session. The extension now reads OMP's
  `ctx.agent`, skips the claim for a subagent and posts its events with
  `agent_id`, which the router treats like an OpenCode child session.
  `drop_subagent_captures` now covers OMP subagents too, and an advisor's tool
  calls stay with the session they advise (#1779).
- The openai-compat strict path now treats an engine 501 structured-output
  rejection as a capability gap and falls back to the tolerant parser. It used
  to return the 501 as a transient failure, so the bootstrap chunk retry loop
  repeated a call that failed the same way each time.

## [3.2.9] - 2026-10-27

### Fixed

- Fixed Antigravity CLI hooks on Windows failing when the install or profile
  path contains spaces — bare hook commands are now caret-escaped (#1767).
- `ai-memory read-page` now refuses explicitly empty scope flags (`--workspace`
  and `--project`), empty `--path`, and an empty search query before resolving
  scope or sending a request to the server (#1769).

- `ai-memory finalize-session` now refuses explicitly empty scope flags
  (`--workspace` and `--project`) before resolving scope or querying the server
  (#1771).

- Admission webhook URLs are validated when the chain is built: only
  `http://` and `https://` URLs are accepted. A webhook configured with any
  other scheme (`file:`, `ftp:`, a custom scheme), a bare hostname, or an
  empty URL could never be called, yet previously loaded fine and then
  errored on every covered write at request time — under a `reject` failure
  policy that aborted each write. The server now refuses to start and names
  the offending webhook instead (#1766).

## [3.2.8] - 2026-10-27

### Fixed

- `ai-memory restore-page` now refuses empty or whitespace-only `--path` and
  `--from` values before resolving scope, authentication, or sending a request
  to the server (#1764).
- `ai-memory message` subcommands (`send`, `pop`, and `cancel`) now refuse
  explicitly empty scope flags and targets before reading stdin or sending
  any request to the server (#1761).
- `ai-memory rename-project` now refuses an explicitly empty `--to` target
  name before sending any request to the server (#1759).
- `ai-memory write-page` now refuses explicitly empty scope flags
  (`--workspace` and `--project`) as well as an empty `--path` before
  reading stdin or sending any request. Passing an empty `--project ""`
  previously bypassed the flag check while falling back to resolving the
  project from the current working directory (#1757).

## [3.2.7] - 2026-10-26

### Fixed

- Fixed `ai-memory doctor` native memory inspection omitting Antigravity CLI
  and using a Claude-only synthetic probe (#1745).
- Fixed native hook backlogs repeatedly missing their 250 ms mid-session
  delivery window on loaded macOS hosts. Threshold catch-up now launches the
  long-budget detached drainer, and POSIX fallback hooks use macOS's real
  Application Support data directory for spool and auth state (#1744).

## [3.2.6] - 2026-10-26

### Fixed

- Fixed `ai-memory-wikisync` scope-adoption warnings containing long runs of
  spaces where source formatting had leaked into the displayed sentence.
- Fixed opt-in cold-page compaction replacing a newer user edit with the stale
  episodic body and metadata it had selected earlier. The sweep now writes the
  whole compaction batch only when every selected page version is still latest;
  one changed page leaves the entire batch untouched for the next sweep (#1721).
- Automatic backfill no longer flashes a console window for each Git probe on
  Windows. Git children inherit `CREATE_NO_WINDOW`, and a run resolves each
  harness's session directory only once (#1727).
- The OpenCode version probe now waits up to 10 seconds instead of 2, allowing
  cold-start executable scanning and loaded hosts without treating a working
  installation as hung (#1718).
- Fixed agentmemory imports resuming over destination body edits that retained
  the original attribution footer. A resume now requires the complete body to
  match a planned version before using its page id for the next conditional
  write; identical imports still resume without duplicate versions (#1726).
- Refused restore archives whose `db/memory.sqlite` snapshot is absent,
  empty, or has no applied ai-memory migration history before replacing any
  live data. Opening those sources previously initialized a new empty store
  and let `restore --force` discard the previous database and wiki (#923).
- Fixed `restore-agents` skipping files whose contents matched the archive
  but whose Unix permissions differed, leaving executable plugins without
  their execute bits. Permission-only changes now appear in the preview and
  require `--apply --force`, with the usual backup copy (#962).
- Fixed a saturated hook server blocking delivery to other servers sharing
  the native spool. HTTP 429 now pauses only that endpoint for the current
  drain pass, preserving unacknowledged events and their retry budget across
  batched, fallback and retry delivery paths (#1283).
- Fixed `ai-memory-wikisync sync` overwriting a concurrent server edit when
  importing a repository edit. Edited files now use one full page read for
  classification and the write precondition; a second read after a 304 could
  previously accept the newer version without checking for a conflict (#986).
- Restored affirmative profile preferences about tools, browsers and MCP.
  The capability-ban filter also discarded statements such as "Always use
  tools to verify facts"; it now requires negative or disabling wording.
  Capability bans still need explicit cross-project scope (#1678).
- Fixed `restore-page` accepting an explicitly empty `--workspace` or
  `--project` and restoring a page in the current checkout's scope instead.
  Empty and whitespace-only values are now refused before any request; omit
  the flags to intentionally use the current scope, extending the guard
  already used by purge commands (#1675).
- `ai-memory-wikisync` records the server, workspace and project its export
  state came from and refuses to reuse a destination for another scope before
  writing anything. Reusing one made every page of the previous project read
  as "deleted on the server", so `sync --propagate-deletes --apply` removed
  those files and emptied the state. `--adopt-scope` is the explicit way to
  take a destination over, and a baseline written before the field existed is
  adopted on its first run with a warning (#1708).

## [3.2.5] - 2026-10-25

### Fixed

- `ai-memory backup` and `ai-memory backup-agents` now carry a size that
  would round to `1024.00` of the current unit into the next one. A backup
  of 1 MiB - 5 bytes was printed as `1024.00 KiB` (#1705).
- The OKF migration dialog now carries an archive size that would round to
  `1024.0` of the current unit into the next one. An archive of 1 MB - 51
  bytes was printed as `1024.0 KB` (#1706).

## [3.2.4] - 2026-10-25

### Security

- A restricted project now stays closed when its access-mode or grant query
  fails. The common authorization resolver previously degraded these store
  failures to an open project, so an unrelated authenticated user could gain
  access during a database fault. Unknown projects and forward-unknown access
  modes retain their compatibility behavior, and normal root, creator and
  grant access is unchanged.
- Human-auth endpoints now log unexpected store and task failures server-side
  and return a stable `authentication unavailable` response. Login and
  recovery previously returned raw SQLite or task error text before the caller
  authenticated; password-change conflicts also no longer expose store errors.

### Fixed

- `ai-memory move-session` now refuses explicitly empty scope flags
  (`--from-project`, `--from-workspace`, `--to-workspace`, and `--to`) before
  sending any request. Passing an empty string like `--from-project ""` previously
  bypassed the flag check while falling back to deriving the project from the
  current working directory, which triggered an unintended batch move of all
  sessions from the current repository (#1698).

- `ai-memory delete-page` now refuses explicitly empty scope flags (`--workspace`
  and `--project`) as well as an empty `--path` before sending any request.
  Passing an empty `--project ""` previously bypassed the flag check while falling
  back to deriving the project from the current working directory, which risked
  deleting the page from the local repository (#1700).

- `ai-memory rename-workstream` now refuses explicitly empty scope flags
  (`--workspace` and `--project`) as well as empty workstream names (`--from`
  and `--to`) before inspecting the repository or sending any request.
  Passing an empty `--project ""` previously bypassed the flag check while
  falling back to resolving the project from the current working directory (#1702).

- Fixed `ai-memory setup` treating another service's HTTP 200 response as a
  healthy ai-memory server. Setup now checks the bounded `/healthz` JSON,
  reports an occupied address with port/configuration remedies, and skips
  MCP/admin probes when the health response is unrecognized (#1647).

- Preserved repository edits saved while `ai-memory-wikisync export --apply`
  fetched server pages. Export now rechecks each file before replacing it,
  as two-way sync already did, and refuses a changed file even with `--force`
  without advancing its export state (#986).

- Codex's own memory-writing agent no longer appears as captured sessions.
  Codex runs a background "memory writing agent" from `$CODEX_HOME/memories`
  (the default `~/.codex/memories`) to consolidate its memory; the hooks
  captured each run as a normal session, so one project of 78 sessions and
  ~2,600 observations existed for work nobody did, and it returned with the
  next run after a purge. Those events are now accepted and stored nowhere,
  recognized by the directory (any `…/.codex/memories`) or by the agent's
  `## Memory Writing Agent` prompt header, and transcript imports
  (`backfill`, the `run` ledger, `recover`) skip them for the same reason
  (#1674).

- `memory_query(answer=true)` now validates model-generated citation paths
  against the snippets supplied in that request. Unknown paths and paths
  shared by distinct page versions withhold the answer, while retrieval hits
  remain available with an `answer_unavailable` note. Repeated citations are
  deduplicated in model order; the default query path makes no added calls
  (#1682).
- `ai-memory write-page` and `restore-page` now print the last eight
  characters of the page id instead of the first eight. Page ids are UUIDv7,
  so the first eight are a timestamp prefix that every page written within
  about a minute shares, and the printed `page_id` was the same for all of
  them. The web UI already shortens ids this way (#1693).

## [3.2.3] - 2026-10-24

### Changed

- `ai-memory hook` and `ai-memory hook-drain` now run on a single-threaded
  tokio runtime. Both are spawned once per agent event and answer one request,
  and the multi-threaded default started a worker thread per CPU before the
  command did any work: on a 32-core machine every hook call paid to spawn and
  join 32 threads for one short HTTP request. Every other subcommand keeps the
  multi-threaded runtime (#1669).

- `purge-project --confirm` without `--project`/`--project-id` now prints the
  project it resolved from the current directory and the equivalent command
  that names it, before the irreversible request. Naming the target will be
  required in 4.0: from the wrong directory the derived name is the one project
  nobody meant to delete, and a flag that spells it out is the only way to tell
  the two cases apart (#1642).

### Fixed

- A capture whose `.ai-memory.toml` names a promoted project's old name (its
  v2 basename, now the project's `legacy_name`) no longer creates a second,
  empty project under that name. The read path already resolved the old name
  to the promoted project, so the twin made every later lookup of that name
  fail as ambiguous until it was purged — and the next capture from the same
  checkout created it again. The capture path now reuses the project the read
  path resolves, and refuses an already-ambiguous name instead of adding a
  third row (#1657).
- The cross-project profile no longer promotes an agent task brief into a
  default for every project. Two more filters now apply: a prompt that wraps a
  transcript or asks for a verbatim reply is the signature of a program
  driving the agent through its SDK, and none of it is harvested; and a
  sentence that switches off one of the agent's own capabilities ("Do not use
  any tools.", "Never call browser_close") only becomes a preference when it
  states cross-project scope. Two scripted one-shot prompts had reached
  `min_projects` and shipped "do not use any tools" as a `tools` default with
  confidence 0.95, which made agents ask for facts instead of looking them up
  in the wiki they were already in (#1648).
- `purge-project --project ""`, and an empty `--project-id`/`--workspace`/
  `--from`/`--to-workspace` on `move-project`, `purge-session` and
  `rename-project`, are now refused before anything is sent. An empty flag
  passed the "was the target named" check and then resolved as if it had been
  omitted, so a script that passed an unset variable reached the project its
  current directory resolved to — a real purge from an explicit-looking
  invocation (#1642).
- `ai-memory workstream-search` now labels a historical tool call or tool
  result as completed evidence, as the managed-workstream docs describe. Its
  text output used the event's role, which every transcript adapter sets to
  `assistant` on a tool call, so a past command read like an assistant action
  still to run (#1629).
- `install-hooks --agent grok` run from the home directory no longer stops
  with "Grok project configuration ~/.grok/config.toml may override
  GROK_HOME". With the default `GROK_HOME` that file is Grok's own user
  config, which Grok reads only as the user layer (`grok inspect` reports no
  project layer there), so it is no longer mistaken for a project overlay. A
  real overlay is still refused, including `~/.grok/config.toml` when
  `GROK_HOME` points elsewhere (#1636).
- The OpenCode, OpenCode 2, OpenClaw, Pi and OMP integrations installed with
  `--capture-mode allowlist` no longer send the handoff (or OpenCode's recap)
  request from a repository without a `.ai-memory.toml` marker. They already
  dropped its capture, but the server answers that request by resolving the
  directory into a project, so opening one of these agents in an unmarked
  directory left an empty project named after it. The native hook already
  returned before the request; these integrations call the server directly
  (#1641).
- An auto-improve full-page proposal is now rejected when its body has two
  identical headings or more than one H1, the two checks the patch path
  already applies to every body it materializes. A full-page proposal is
  auto-approved whenever approval is not required, and the page it wrote was
  then permanently un-patchable: the patch path refuses on the target's own
  duplicate headings before it materializes any edit, so no later proposal
  could repair it (#1635).
- `memory_feedback` now answers a path with no current page in the resolved
  project with `invalid_params` (-32602) rather than `internal_error`
  (-32603). An absent caller-supplied target is the request being wrong, not
  the server failing, and -32603 tells a client to retry a path that can
  never succeed. This was the last tool reporting an absent target as a
  server fault; genuine store failures are still `internal_error`, and the
  message is unchanged (#1634).
- A Qwen Code `UserPromptSubmit` body is now capped and scrubbed before the
  native hook spools it. The per-event cap covered `prompt`, `message` and
  `text`, but Qwen's prompt arrives in `submitted_prompt` — the field the
  harness-specific extraction reads — so a Qwen prompt reached the local spool
  and the server at full length with no client-side redaction pass. The field
  is now capped alongside its siblings; nothing falls back to the generic
  `prompt`, so submission provenance is unchanged (#1633).
- The forget sweep now keeps an already-compacted page terminal when
  `compact_cold_episodic` is off — the default everywhere. The guard that made
  a page carrying the V65 `compacted_at` marker "neither re-compacted nor
  evicted" sat inside the compaction arm only, so with compaction off such a
  page was tombstoned and then hard-deleted. The marker is not A2's alone: the
  A3 cold-cluster dedup merge-note stub and the B2 dream pass both stamp
  `compacted: true` under their own flags, so the durable residue a merge chose
  to keep could be destroyed without anyone enabling compaction. A
  non-compacted cold page is still evicted exactly as before (#1632).
- A project whose every page has passed its TTL is read as new again when
  the profile digest sizes itself. The newness probe was the one `pages` read
  in the profile module without the expiry guard its three siblings apply, so
  such a project still counted as having memory: it got the smaller
  established-project digest and lost the note offering
  `ai-memory profile apply`, with no live page left to show for it (#1631).
- The first start after the 3.2.0 upgrade no longer slows down as the
  one-time CJK index backfill (V87) progresses. Each batch filtered the source
  table from its first row again, so the pass probed every row it had already
  indexed once more per batch: quadratic in the row count, and hours of
  startup on a store with 1.6 million observations while `serve` answered
  nothing. Each batch now resumes after the last rowid it indexed, so every
  row is examined once (#1652).
- Restoring a page from a checkpoint (`/admin/restore-page`) no longer
  rewrites the restored file's `generated.at` to the current time when the
  checkpoint is already OKF-conformant. The restore now keeps the
  checkpoint's own timestamp when conformance leaves the rest of its
  frontmatter unchanged and the file on disk holds other content, so a
  checkpoint emitted by ai-memory restores byte for byte whatever the clock.
  When the file on disk already holds the same content, its timestamp is kept
  so file and row stay aligned; checkpoints that need conformance still go
  through the existing inheritance and stamping rules (#1671).
- The native Windows Docker wrapper now recognizes `upgrade` after valid
  `--config` or `--data-dir` global options and pulls the image instead of
  forwarding `upgrade` into the helper container. Unknown and malformed
  options still reach the CLI parser (#1667).
- `ai-memory run codex` no longer starts a new session when Codex has
  compressed the linked rollout. Codex keeps a rollout it has not written for
  a week as `rollout-*.jsonl.zst`, which the launcher did not recognize, so it
  reported the session as missing and repointed the workstream to a fresh one.
  The compressed copy is now read for the resume, the pre-launch baseline and
  the transcript import, and the plain file wins when both exist. `backfill`
  and the session listings see compressed Codex sessions too (#1653).
- Updated tokio to 1.54.1 in the server, relay, importer and wikisync
  lockfiles. 1.52.3 and the 1.53.x releases before 1.53.3 fall inside
  RUSTSEC-2026-0386, an unsound advisory for `AsyncFd` constructors that
  nothing here calls, and the `cargo-deny` gate failed on every pull request
  from the moment the advisory was assigned (#1658).
- A write that names an ambiguous project now reports the workspace it was
  resolved in. The refusal read "project 'api' is ambiguous in workspace 'the
  resolved workspace'" on the write path (`ai-memory run`, explicit MCP
  writes, profile writes), while the read path already named the workspace
  (#1657).
- `ai-memory user list` and `ai-memory api-key list` now size their columns
  by terminal display width rather than bytes, as `list-projects` and the
  grants tables already do. An accented username, display name or key label
  no longer widens its column with phantom padding, and a double-width CJK
  name no longer shifts the cells after it (#1625).

- `install.sh` now runs its smoke test of the downloaded binary from beside
  the install directory (`~/.local/lib`), not from the temporary work
  directory. On a host whose `/tmp` or `TMPDIR` is mounted `noexec`, nothing
  can be executed there, so the install stopped with "the downloaded binary
  does not run on this machine" for a release that runs from where it is
  installed. A binary that really does not run is still refused, naming the
  directory it was tried from, and its staged copy is removed (#1623).
- The document importer no longer drops a VTT or SRT cue that follows two
  blank lines (or any even number of them). The subtitle reader split cues on
  a single blank line, so the extra one was left at the top of the next block,
  and a block that started with an empty line was skipped whole. A WebVTT file
  whose header was followed by two blank lines lost its first cue, or was
  rejected as containing no extractable text when that was its only cue.
  WebVTT allows any number of blank lines between blocks; the reader now skips
  them before reading a block.
- The example auto-improve eval scorers in `docs/examples/auto-improve-eval/`
  no longer reject pages written in a language other than English. They
  required `## Purpose`/`## Overview` and `## Steps`/`## Checklist` headings in
  procedures and English imperatives in rules, and read the Portuguese and
  Spanish word "todo" as a TODO placeholder, so a correct procedure in
  Portuguese or Japanese failed. They now check structure only: an H1, an
  upper-case TODO/TBD, a `##` section and a list of steps, text beyond the
  heading and its length counted in characters. `score_proposal.sh` no longer
  embeds Python: it is the same scorer in POSIX `sh` and `awk`, so it runs in
  the official Docker image, which has no `python3`. The docs no longer call
  the Python scorer dependency-free and say how to point the eval command at a
  script inside the container (#1640).
- Kimi Code gets the compiled project brief on the first prompt of a session
  only, also in a checkout outside `$HOME` whose only `[briefing]` opt-in is
  the operator-home marker. The handoff request takes the home marker as its
  fallback for any cwd, but the once-per-session gate looked for a marker with
  a walk that stops at the checkout root outside `$HOME`. The gate stayed
  shut, no brief marker was written, and every prompt asked for the brief
  again. The gate now reads the same marker as the request (#1665).
- The startup warning about unusable proxy variables now also fires when the
  user name or password in `HTTPS_PROXY`, `HTTP_PROXY` or `ALL_PROXY` (or a
  lower-case spelling) holds an unencoded `#`, `/` or `?`. The URI grammar
  ends the host at that character, so the client sent provider and login
  requests to a host made of the start of the credentials, such as
  `alice:18080` for `http://alice:18080#k@proxy.example:3128`, and the failure
  looked like a connection error to a host nobody configured. The warning
  names the variable and the character, not the value, and the network
  behaviour is unchanged (#1637).

## [3.2.2] - 2026-10-22

### Fixed

- Fallback-provider circuits now honor bounded retry hints instead of retrying
  a quota-exhausted candidate every 30 seconds. HTTP `Retry-After` takes
  precedence; Gemini's `google.rpc.RetryInfo.retryDelay` is read from the full
  scrubbed error body before its diagnostic text is cut to 1 KiB. Hints are
  clamped to 30 seconds through one hour, remain scoped to one chain entry, and
  never enlarge the logged provider body (#1619).
- Fixed the PowerShell Docker wrapper leaving native managed commands without
  the root bearer stored in a named volume. Native `install-hooks` now refreshes
  a host copy under the user's local app-data directory once, and `run`,
  `show`, `continue`, `resume`,
  `workstreams`, and `rename-workstream` reuse it without starting a container;
  explicit token and bind-mounted data-dir settings still take precedence
  (#1603).
- Fixed Antigravity print-mode managed runs recording no user prompt because
  `agy --prompt` does not append to shared `history.jsonl`. When that history
  yields no prompt, export now reads only explicit `USER_INPUT` records from
  the conversation's bounded, containment-checked brain transcript (#1605).
- Kept Claude Code's combined SessionStart context below its fixed 10,000
  character inline limit. Profile and handoff sections are independently
  bounded, must-see handoff/continuity/inbox notices take priority, and an
  omitted managed ledger leaves a `workstream-search` pointer instead of
  pushing the entire response into an unread file (#1606).

- Corrected the startup error for a gap in SQLite migration history. A
  skipped earlier migration is now reported as missing from the history,
  instead of claiming the store is newer than the binary. The store still
  refuses to open until its migration history can be reviewed (#1612).

- Fixed the POSIX Docker wrapper routing host commands into the helper
  container when `--config` or `--data-dir` preceded the command. Managed
  launches, MCP bridges and lifecycle hooks now retain their native host
  route and complete argument list with either global-option syntax (#1602).

- Fixed native transcript imports dropping a whole session when one JSONL
  record exceeded the 1 MiB per-record cap, as a Claude Code screenshot in a
  tool result does: `ai-memory backfill` imported nothing from the session,
  and an `ai-memory run` recorded its transcript import as failed. The record
  is now skipped as an extraction loss, its tail read in bounded chunks that
  still count toward the 64 MiB source cap, and the rest of the session is
  imported; a record still being written is left for the next read, not
  skipped half-way. The transcript baseline steps over it the same way, so a
  degraded run's recovery cursor and its exact replay agree. An annotation
  marks the gap, and shows in a managed run's ledger as an import note, so the
  capture policy fails closed: a tool result without a call id (Kimi, Grok)
  later in the same turn is treated as an orphan, since the skipped record may
  have been its call under an ignored path. `backfill` and `recover` print how
  many records they skipped on stderr, `backfill` also under `--quiet`
  (#1613).

- The `user grants` and `project grants` tables now measure terminal display
  cells, so accented and double-width CJK workspace, project and user names
  keep the `USERNAME` and `LEVEL` columns aligned.
  ([#1564](https://github.com/akitaonrails/ai-memory/pull/1564))
- The LLM dream pass no longer writes a cross-scope wikilink that does not
  resolve. Every other consolidation write runs its proposed bodies through the
  cross-scope link guard, but the dream pass never did, so a `[[project:path]]`
  carried in from a cluster member's body — or invented by the model — reached
  the merged survivor and minted a dangling cross-project edge that the lint
  pass reported on every later run and nothing could clear.
  ([#1566](https://github.com/akitaonrails/ai-memory/pull/1566))
- The desktop installer no longer hangs on "Starting the setup page" when
  `ai-memory setup --web` logs heavily. It read the child's stdout for the
  whole run and its stderr only afterwards, so once that unread pipe filled
  (64 KiB) the child blocked on its next log line and never printed the page's
  address, leaving the window on the status line with no error. Both streams
  are now read at the same time.
  ([#1567](https://github.com/akitaonrails/ai-memory/pull/1567))
- The importer no longer carries a UTF-8 BOM into an imported text or Markdown
  document. `document --file notes.md` on a file saved with a BOM — what
  Notepad, VS Code's `utf8bom` encoding and Excel's "CSV UTF-8" export all
  write — stored a body beginning `\u{feff}# Overview`, so the first heading
  stopped being a heading. Nothing downstream removed it, since U+FEFF is
  neither whitespace nor a control character, and the transcript extractor in
  the same file already stripped it.
  ([#1568](https://github.com/akitaonrails/ai-memory/pull/1568))
- A workbook that contains a chartsheet now imports its worksheets instead of
  failing outright. OOXML lists chartsheets and dialogsheets as `<sheet>`
  elements alongside worksheets and only the relationship type tells them
  apart, so a chart tab created by Excel's "Move Chart -> New sheet" had no
  worksheet relationship and aborted the whole extraction; a workbook of only
  chartsheets still reports that it contains no worksheets.
  ([#1569](https://github.com/akitaonrails/ai-memory/pull/1569))
- Skip an oversized session-header record instead of failing the read when the size cap's boundary cuts a multi-byte character, so one unreadable transcript no longer aborts discovery or lookup for the other sessions beside it ([#1570](https://github.com/akitaonrails/ai-memory/pull/1570))
- `/api/v1/search` no longer tells the browser it may reuse a search response
  for 30 seconds. The handler takes an owner filter that reaches the hybrid
  ranker, so both the ranking and each hit's observation snippet depend on who
  asked, and a credential switch at the same URL inside that window could be
  answered from the browser cache without the filtering path running. The
  endpoint now sends `private, no-store`, as every other owner-scoped route in
  the same module already does.
  ([#1571](https://github.com/akitaonrails/ai-memory/pull/1571))
- `ai-memory recover` now recovers a GitHub Copilot CLI session. The recovery
  journal records `copilot` for a degraded or finish-failed `ai-memory run
  copilot`, but the reader had no entry for that name, so recovery reported
  `journal names unsupported harness 'copilot'` and retained the entry on every
  rerun, leaving the transcript unrecovered. The same gap keyed the quarantined
  hook events with `copilot` instead of `copilot-cli` and sent an exportable
  Copilot transcript down the spool-only path.
  ([#1572](https://github.com/akitaonrails/ai-memory/pull/1572))
- `ai-memory status` now reports an unreadable recovery journal while the
  server is down. The offline recovery hint read the journal error, used it to
  decide whether to print anything, then printed neither branch's copy of it:
  a truncated `recovery-journal.json` left the human line saying `repair
  unrecorded runs (0 journaled)` and the `--json` line saying
  `{"journal_pending": 0, "spool_pending": 0}`, a machine-readable all-clear
  for a journal that cannot be parsed.
  ([#1573](https://github.com/akitaonrails/ai-memory/pull/1573))
- `purge-project` now keeps `--force` and `--compact` in the re-run command its
  refusal prints. The dry-run preview above it is computed with the operator's
  own flags, but the printed command dropped them, so pasting it after a
  `--force` run came back as a 409 `managed run lease is active` — the exact
  condition `--force` overrides — and a `--compact` run quietly reverted to a
  logical delete ([#1574](https://github.com/akitaonrails/ai-memory/pull/1574))
- `move-project` now keeps `--force` and `--on-conflict` in the re-run command
  its refusal prints. Both flags are honoured in the request the command
  builds, but the printed command dropped them, so pasting it after an
  `--on-conflict overwrite` run fell back to the `block` default and came back
  as a 409 listing the conflicting paths instead of merging them, while a
  dropped `--force` put the active-project guard back in place
  ([#1575](https://github.com/akitaonrails/ai-memory/pull/1575))
- The compaction recap now reaches Claude Code, Codex and Qwen Code while an
  external producer owns capture. A `reload context` prompt is answered
  through the `UserPromptSubmit` context envelope, but that delivery path was
  missing from the set exempt from `AI_MEMORY_CAPTURE_OWNER` suppression, so
  the hook returned an empty response before it could fetch the recap. Every
  enqueue and drain on the path stays gated on the external owner, so the
  exemption delivers context without capturing anything.
  ([#1576](https://github.com/akitaonrails/ai-memory/pull/1576))
- Fixed the SessionEnd consolidation queue retrying a provider failure that a
  later attempt cannot clear. The queue's terminality check hand-enumerated
  only the deterministic structured-response shapes, so a rejected or expired
  credential, an unconfigured provider, a schema failure and a
  malformed-request `4xx` were all retried: one expired API key burned the
  full five-attempt cap — five complete consolidation prompts over 7.5
  minutes — for every ended session, logging "queued for retry" four times.
  The check now defers to `LlmError::is_transient`, the predicate the
  in-process consolidation and bootstrap retry loops already use, so only a
  `429`, a `5xx` or a transport timeout/connect failure keeps the bounded
  backoff and every deterministic failure settles the job terminal with the
  heuristic session page left in place
  ([#1581](https://github.com/akitaonrails/ai-memory/pull/1581))
- Fixed the document importer's subtitle reader dropping WebVTT cues whose
  identifiers begin with `NOTE` and rejecting CR-only WebVTT files as empty.
  It now distinguishes comment tokens from cue identifiers and normalizes
  CR, LF, and CRLF before splitting VTT/SRT cues. (#1601)

- Fixed the profile digest cutting an entry's line at 240 bytes with no
  sign of the cut: a `summary`, `abstract` or first prose line over the limit
  was clipped mid-word, so the agent read part of a rule as the whole rule.
  The line now ends in `…` inside the same 240 bytes, and
  `docs/cross-project-profile.md` states the limit next to `summary`.
  (#1608)
- `install-mcp --client freebuff --apply --auth-token` now stores the key in
  `<data_dir>/auth-token`, where the hooks keep theirs, and writes the FreeBuff
  entry with `--data-dir` and no token, as it already did for the Claude Code
  (`--session-aware`) and Muse bridge entries. FreeBuff's entry is always the
  session-less `mcp-bridge` and already carried that `--data-dir`, but the key
  was written into `~/.agents/mcp.json` as `env.AI_MEMORY_AUTH_TOKEN`, outside
  the data dir's file permissions and outliving a rotation. The key still stays
  in the entry whenever the bridge would not reach it: a configured bearer that
  would win, a different key already stored for the hooks, hooks that sign in
  with OIDC, a failed store, a different endpoint, the Docker helper, or a
  snippet that is only printed.
  ([#1593](https://github.com/akitaonrails/ai-memory/pull/1593))
- `install-mcp --client codex` now prints the same table name `--apply` writes.
  The printed snippet hand-interpolated `[mcp_servers.<name>]`, so `--name
  ai.memory` printed a header a TOML reader resolves as three nested tables
  rather than one server, and `--name "my memory"` printed an invalid header
  that breaks the whole `config.toml` it is pasted into — while `--apply`
  quoted the key correctly all along. The printed table is now built with the
  apply path's own `toml_edit` writer; output for an ordinary name is
  unchanged.
  ([#1594](https://github.com/akitaonrails/ai-memory/pull/1594))
- Every command except `hook` and `mcp-bridge` now warns, naming the variable
  but not its value, when `HTTPS_PROXY`, `HTTP_PROXY` or `ALL_PROXY` (or a
  lower-case spelling) is set to something the HTTP client cannot use: bytes
  that are not UTF-8, such as a Latin-1 password, a URI with an unencoded
  space or non-ASCII character, or an unsupported scheme. The client skips
  such a value and connects directly, so provider and login requests used to
  time out on a network that blocks direct egress, or bypass a required proxy
  where it does not, with nothing pointing at the proxy setting.
  ([#1565](https://github.com/akitaonrails/ai-memory/pull/1565))
- `init`, `auth` and `auth enable` print paths on Windows without the `\?# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

This file holds the current major line. Earlier lines are archived per major
version in [`docs/changelog/`](docs/changelog/):
[2.x](docs/changelog/2.x.md), [1.x](docs/changelog/1.x.md) and [0.x](docs/changelog/0.x.md).

  verbatim prefix of the canonical data dir, in their output and their errors,
  as the hook and service commands already did, and so does the
  `ai-memory starting` line every command logs. A path copied from those
  messages now works in `cmd` and in scripts that look for it.
  ([#1565](https://github.com/akitaonrails/ai-memory/pull/1565))

- Corrected the Docker rollback instructions to retag the prior digest and recreate the service without pulling the newer tag. ([#1585](https://github.com/akitaonrails/ai-memory/pull/1585))

- Corrected Docker backup instructions to use an online server snapshot or stop the container before copying its data. ([#1586](https://github.com/akitaonrails/ai-memory/pull/1586))

- Corrected the multi-user migration command to pass the pepper length with `--bytes`. ([#1587](https://github.com/akitaonrails/ai-memory/pull/1587))

- Corrected the API smoke test to use the running server’s configured bearer instead of a newly generated token. ([#1588](https://github.com/akitaonrails/ai-memory/pull/1588))
- Fixed restoring a page from a checkpoint leaving a pre-OKF file on disk.
  `restore-page` wrote the checkpointed bytes verbatim while the three
  sibling write paths conform theirs, and the row it indexes is conformed at
  the store's write choke point either way — so only the file was left
  behind. Restoring the pre-OKF checkpoint every migrated install carries
  then broke `export-okf` for the whole project with "run the server once to
  migrate", which the one-shot wiki migration never does again, and made
  every `serve` boot re-archive the data dir once the migration archive was
  deleted. The restore now conforms the file like the siblings do;
  conformance is idempotent modulo `generated.at`, which it inherits from the
  file on disk, so an already-conformant page still restores byte-exact.
  ([#1595](https://github.com/akitaonrails/ai-memory/pull/1595))
- Fixed `memory_query` skipping its raw-observation fallback (`raw_hits`)
  whenever an embedder was configured, which the default local embeddings
  are. The vector stream has no similarity floor, so an unrelated page
  kept `hits` non-empty, and an observation from a session with no page
  yet (still open, or ended without SessionEnd) could not be found, while
  the same store with `embedding_provider = "none"` returned it. The
  fallback now runs unless a page matched the query's own terms through
  page FTS, the entity stream or the observation stream; page ranking is
  unchanged (#1600).

- An empty structured answer from a Responses-API model is now reported as
  empty content rather than a JSON parse error. The `opencode`, `openai-oauth`
  and `codex` paths defaulted a missing `output_text` to an empty string and
  handed it to the parser, so the operator saw `serde: EOF while parsing a
  value at line 1 column 0`, naming neither the model nor the cause.
  ([#1529](https://github.com/akitaonrails/ai-memory/pull/1529))
- Detected `core.hooksPath` when a git config set it on the same physical
  line as the `[core]` section header, so `ai-memory-wikisync install-hook`
  no longer writes a `.git/hooks/post-merge` that git would never run.
  ([#1530](https://github.com/akitaonrails/ai-memory/pull/1530))
- Counted a file's final line in `ai-memory-wikisync` diff summaries when it
  does not end in a newline, so the `bytes/lines` figures no longer contradict
  the `first difference at line N` printed beside them.
  ([#1531](https://github.com/akitaonrails/ai-memory/pull/1531))
- `ai-memory run` now refuses an `--env`/`--env-file` entry whose key carries
  whitespace. `--env-file` lines are trimmed as a whole, not per half, so the
  common dotenv spelling `KEY = value` produced a key with a trailing space —
  an entry no shell or harness can read, so the override silently did nothing.
  ([#1532](https://github.com/akitaonrails/ai-memory/pull/1532))
- Discovered a repository page whose `--include` family names a bare top-level
  page (`README.md`), which `ai-memory-wikisync sync` previously left out of the
  repository side entirely, so a newly created one was never imported.
  ([#1533](https://github.com/akitaonrails/ai-memory/pull/1533))
- A Copilot `/responses` answer stopped by `max_output_tokens` is now reported
  as a truncated response naming the model and its output-token count, instead
  of an unexpected response shape reading "no error detail" — `error` is null
  on an incomplete answer, so nothing explained the stop and the class implied
  an unparseable reply rather than a `max_tokens` to raise.
  ([#1534](https://github.com/akitaonrails/ai-memory/pull/1534))
- Omitted TTL-expired pages from the page count in `memory_briefing` and
  `memory_explore`. Every page list in a briefing already hid them, and the
  project cards have since 3.1.x, so a project with an expired page reported
  more latest pages than any list in the same response could show. The
  all-versions total is unchanged, as is `ai-memory status`.
  ([#1535](https://github.com/akitaonrails/ai-memory/pull/1535))

- `memory_read_page` now reads a blank `path` or `query` as omitted, as its
  sibling arguments already do. An empty or whitespace-only `query` searched
  for an empty FTS expression and reported the inevitable miss as an internal
  error (-32603), which a looping client reads as "retry"; an empty `path`
  failed as "invalid path: empty path" and never tried the `query` passed
  beside it. Both now reach the instructive "exactly one of `path` or `query`"
  refusal, and a blank `path` beside a real `query` runs the search.
  ([#1536](https://github.com/akitaonrails/ai-memory/pull/1536))
- Reported a wiki page renamed away with an external tool, which arrives as a
  rename event rather than a removal, so the next auto-commit drops it from the
  tree instead of leaving a checkpoint naming a page that no longer exists.
  ([#1537](https://github.com/akitaonrails/ai-memory/pull/1537))
- Omitted TTL-expired pages from the 7- and 30-day activity counters in
  `memory_briefing`. A page written with a short TTL made a project look
  active while the brief's own recent-page list was empty, which is the
  signal an agent uses to decide how much context to pull. Session and
  observation counters have no TTL and are unchanged.
  ([#1539](https://github.com/akitaonrails/ai-memory/pull/1539))

- Kept literal `<mark>` tags from a page's own text out of search-result
  markup, including balanced pairs that previously looked identical to SQLite
  highlights. FTS now uses internal delimiters that sanitized page content
  cannot forge, and only presentation boundaries turn them into HTML.
  ([#1540](https://github.com/akitaonrails/ai-memory/pull/1540))
- `install.ps1` now refuses a plain-http GitHub release base. The scheme check
  sat inside a condition whose arms already implied https, so it could never
  fire, and an `http://github.com/...` base matched neither arm and skipped it
  entirely — while the archive and its checksum are fetched from that same
  origin, so the checksum proved nothing against an on-path rewrite.
  ([#1541](https://github.com/akitaonrails/ai-memory/pull/1541))
- An unspaced-CJK search carrying `AND`, `NOT` or `NEAR` no longer returns the
  pages the operator excluded. The auxiliary CJK stream discarded every boolean
  operator and `OR`-joined the CJK runs it found, and because that stream is
  unioned into the primary one, `東京 NOT 大阪` fused the 大阪-only pages back in
  and ranked them as if they had been asked for. The stream now declines such a
  query, so unspaced-CJK recall narrows to the pre-feature answer for it instead
  of inverting; `OR` queries are unaffected.
  ([#1542](https://github.com/akitaonrails/ai-memory/pull/1542))
- An `openai-oauth` answer the Codex backend stopped at its output-token
  budget is now a terminal truncation instead of a retryable `502`. The
  streaming parser read `response.incomplete` as a provider fault, so the
  fallback chain advanced to the next candidate and opened a circuit, and the
  SessionEnd consolidation job kept re-sending the same prompt on its backoff
  schedule, each attempt truncating again at the same budget.
  ([#1543](https://github.com/akitaonrails/ai-memory/pull/1543))

- `memory_read_page` now answers a missing read target with `invalid params`
  (-32602) instead of an internal error (-32603). A page absent under the
  resolved scope, and a query that matched nothing, are caller-fixable: the
  store answered, there is simply nothing there, and a client reads -32603 as
  "retry". `memory_status` and `memory_read_session_observations` already
  answer -32602 for an unknown project or session. The messages and the
  auto-resolved-scope hint are unchanged, and a genuine disk or store failure
  on the same path still answers -32603.
  ([#1544](https://github.com/akitaonrails/ai-memory/pull/1544))
- An OpenCode subagent session's end no longer hands the next session a
  sub-task baton. The generated plugin forwarded the session's `parentID` as
  the `agent_id` subagent marker on `session.created` but not on
  `session.deleted`, so the `session-end` request carried no marker, the
  router did not recognize a child session, and it published a summary page
  and an open handoff that the next root session in that checkout consumed.
  ([#1546](https://github.com/akitaonrails/ai-memory/pull/1546))
- `install-mcp --client opencode --flavor <dialect>` now writes the flavored
  URL into the OpenCode entry. Both OpenCode entry builders read the server
  URL directly instead of the flavored one, so the flag was silently dropped
  for a client its own documentation names: a Vertex-routed install got a bare
  URL and 400'd every `tools/list`. OpenCode installs that do not pass
  `--flavor` are unchanged.
  ([#1547](https://github.com/akitaonrails/ai-memory/pull/1547))

- A `title:` or `body:` filter on an unspaced-CJK search now narrows the
  auxiliary CJK stream too. The stream read `:` as a plain run separator and
  dropped the qualifier, so its MATCH searched every indexed column including
  the path, and because that stream is unioned into the primary one,
  `title:支付服务` returned pages holding the term only in their body or path.
  ([#1548](https://github.com/akitaonrails/ai-memory/pull/1548))
- An Anthropic structured answer the model stopped at `max_tokens` is now a
  terminal truncation instead of a successful result. The provider did not read
  `stop_reason`, so a `tool_use` block holding only the JSON produced before the
  budget ran out was returned as a complete answer: a consolidation or bootstrap
  chunk could write a fraction of its pages and report success. On models that
  reject a forced `tool_choice` the same stop reported "no tool_use block"
  instead. Non-structured completions are unchanged — prose cut at the budget is
  still returned.
  ([#1549](https://github.com/akitaonrails/ai-memory/pull/1549))
- Counted a page needing only an L0 abstract embedding in `ai-memory embed
  --dry-run` and `/admin/embed`. A page whose body vector was already current
  appeared in neither the would-embed nor the up-to-date total, so the dry run
  reported no work for a scope where a live run writes abstract embeddings.
  ([#1550](https://github.com/akitaonrails/ai-memory/pull/1550))

- The PowerShell `session-start` hooks for Claude Code, Command Code and Devin
  now wrap the handoff in the same `hookSpecificOutput` envelope their POSIX
  peers emit. On Windows the baton was written as bare text, so the harness
  logged "Hook output does not start with {, treating as plain text" on every
  start and the handoff arrived unstructured instead of as `additionalContext`.
  ([#1551](https://github.com/akitaonrails/ai-memory/pull/1551))
- The Japanese iteration mark 々 (and the other letters of CJK Symbols and
  Punctuation) now stay inside a CJK run. They terminated one, so a word like
  日々 was indexed as two single characters and searching it emitted a bare
  `"日"` that matched every page containing 日 while 日々 itself was unfindable
  as a unit. Indexing changes with this, so existing rows keep their old terms
  until they are rewritten or the index is rebuilt by a compaction.
  ([#1552](https://github.com/akitaonrails/ai-memory/pull/1552))
- `memory_write_page` now refuses a relation target whose `project:` or
  `workspace/project:` scope holds a character the link reader cannot parse,
  such as a space in `my project:notes/x`. The write boundary used a looser
  character class than the reader, so the colon stayed inside the page path on
  read and the write created an edge to a path no page write can ever produce —
  a `links` row that could never be resolved.
  ([#1553](https://github.com/akitaonrails/ai-memory/pull/1553))

- `memory_handoff_cancel` now answers a well-formed `handoff_id` that resolves
  to nothing in scope with `invalid params` (-32602) instead of an internal
  error (-32603). The lookup succeeded and found no row, so the id is the
  caller's to fix, and a client reads -32603 as "retry". The same function
  already answered a malformed id with -32602, and `memory_handoff_accept`
  reports an unknown id as `{"handoff": null}`. The message is unchanged and
  still identical for an absent id and for another operator's, so cancelling
  reveals no more than before.
  ([#1554](https://github.com/akitaonrails/ai-memory/pull/1554))
- `ai-memory run` no longer loses a native session selector that sits behind a
  non-UTF-8 argument. The scan over the forwarded arguments ended at the first
  argument that was not valid UTF-8 instead of skipping it, so a run pinned with
  an explicit `--session`/`--resume` kept no expected session id and fell back
  to post-exit transcript discovery.
  ([#1555](https://github.com/akitaonrails/ai-memory/pull/1555))
- Dropped the merged-away page's `summary:` and `abstract:` from the merge
  stub left behind by cold-cluster dedup and the dream pass. Retrieval
  prefers a frontmatter summary over the body, so the brief and the
  non-keyword hit lists described the stub as if it still held content that
  had moved to the survivor. The pre-merge frontmatter stays reachable
  through the supersession chain; compaction is unchanged.
  ([#1556](https://github.com/akitaonrails/ai-memory/pull/1556))

- The OKF migration now conforms a page nested under a project bundle whose
  file is named `index.md`. Only the bundle root's own `index.md` is reserved,
  but the skip matched on the basename at any depth, so the database row was
  conformed while its file kept pre-OKF frontmatter — and markdown being the
  source of truth, the next reindex de-conformed the page again.
  ([#1557](https://github.com/akitaonrails/ai-memory/pull/1557))
- A root Grok session no longer loses its handoff because a tool used one of
  the subagent marker key names. The shell `post-tool-use` hook matched
  `agent_id` and its siblings as substrings of the whole raw payload, so a key
  of that name nested in `tool_input` or in a structured tool result, or a
  blank top-level value, suppressed the fetch. The gate now reads top-level
  keys with a non-empty string value, like the native router and the
  PowerShell bundle already did.
  ([#1558](https://github.com/akitaonrails/ai-memory/pull/1558))
- `ai-memory list-projects` now sizes its columns by terminal display width
  rather than bytes. Accented names no longer add phantom padding, and
  double-width CJK project or workspace names no longer shift later columns.
  ([#1559](https://github.com/akitaonrails/ai-memory/pull/1559))

- A byte size just under a unit boundary now carries to the next unit instead
  of printing a magnitude that unit cannot hold. The scaling loop stopped at
  `value < 1024.0` while the result is rendered with one decimal, so a
  database of 1 MiB minus six bytes made `ai-memory status` report
  `1024.0 KiB on disk` rather than `1.0 MiB`; `reclaim-ledger-versions` could
  likewise print `1024.0 KiB -> 1.0 MiB` for a six-byte difference.
  ([#1562](https://github.com/akitaonrails/ai-memory/pull/1562))

- A popped message can no longer pass its own text off as `ai-memory`'s. The
  human rendering of `message pop` printed the sender's subject above the
  security notice and the body between two literal fence lines, neither
  escaped, so a newline in the subject forged lines in the provenance block
  and an `---- end of body ----` line in the body closed the fence early. The
  subject now renders on one line, body fence markers are neutralized, and
  terminal control sequences are stripped; both JSON paths remain structural.
  ([#1563](https://github.com/akitaonrails/ai-memory/pull/1563))

- Hardened the privacy strip. It now matches credentials across invisible
  formatting characters while storing text that matches nothing byte for
  byte, so emoji sequences and scripts that need joiners are untouched. It
  also redacts PGP private keys and private-key blocks that have no end line,
  as long as a key-body line follows the header, so prose that only names a
  header is kept. Tag characters outside an emoji flag, a byte-order mark
  after the start of the text and the invisible math operators are stripped.
  The allowlist no longer exempts private keys, and blank `[sanitize]
  allowlist` entries are ignored with a warning at startup. The client scrub
  shared by the relay and importer companions follows the same rules.
  Reported by @FabioLeitao.
  ([GHSA-jpcg-w5c5-wcv6](https://github.com/akitaonrails/ai-memory/security/advisories/GHSA-jpcg-w5c5-wcv6))

- Tightened how client commands decide that a server URL is on this machine
  before using the install's root token. The check now reads the host the
  HTTP client would connect to and refuses any URL that carries user
  information. `ai-memory upgrade` uses the same check for its remote-server
  note. Reported by @FabioLeitao.
  ([GHSA-jpcg-w5c5-wcv6](https://github.com/akitaonrails/ai-memory/security/advisories/GHSA-jpcg-w5c5-wcv6))

- `ai-memory restore` no longer replaces an existing live `config.toml` with
  the backup's by default, because a config can run commands and redirect
  data. The backup's copy is saved beside it as `config.toml.from-backup`
  (owner-only) with a notice; pass the new `--with-config` flag to restore it
  in place as before. A data dir with no config still gets the backup's. When
  the live config is kept and the restored database holds API keys, its pepper
  must match them, or the restore stops before changing anything and names
  `--with-config`. Reported by @FabioLeitao.
  ([GHSA-jpcg-w5c5-wcv6](https://github.com/akitaonrails/ai-memory/security/advisories/GHSA-jpcg-w5c5-wcv6))

- `install-mcp --client codex` now makes Codex ask before running ai-memory's
  destructive tools. The read tools still run without a prompt; every tool
  annotated destructive (deleting or restoring a page, the forget sweep,
  accepting or cancelling a handoff, popping or cancelling messages, recall
  feedback) gets a per-tool `approval_mode = "prompt"`, and a re-install keeps
  per-tool settings you already chose. Re-run `install-mcp --client codex
  --apply` to update an existing entry. Reported by @FabioLeitao.
  ([GHSA-jpcg-w5c5-wcv6](https://github.com/akitaonrails/ai-memory/security/advisories/GHSA-jpcg-w5c5-wcv6))

- A server profile's `roots` now admit a checkout whose Windows cwd differs
  from the registered root only in case. `Path::starts_with` compares
  components byte-exactly, so a root added as `C:\Work\team-b` refused
  `C:\work\team-b\repo` and every event captured there was dropped as
  `rejected-outside-roots`, even though the home marker's own path routes
  already fold case under a drive-letter or UNC root. POSIX roots stay
  case-sensitive.
  ([#1538](https://github.com/akitaonrails/ai-memory/pull/1538))

### Security

- A malformed OAuth entry in `auth.json` no longer prints the stored value in
  its error. When a field held a value of the wrong type, such as a token
  written into `expires` by a hand edit or a provisioning script, the parse
  error quoted the token, and from there it reached terminals, CI logs and
  captured hook output. The error now names the type it found with the value
  replaced by `<redacted>`.
  ([#1565](https://github.com/akitaonrails/ai-memory/pull/1565))

## [3.2.1] - 2026-10-22

### Fixed

- Fixed a 3.2.0 regression that serialized local document embedding and
  dropped the vector stream from queries that raced a document embed: the
  local embedder's capacity was hardcoded to two slots (one document, one
  query), and a query finding both busy degraded instantly to lexical
  search. The scheduler is now sized from the CPU (half the available
  parallelism, clamped to between 2 and 6 slots, documents capped at
  capacity minus one so a slot stays query-reserved), and a query waits up
  to 250 ms for a slot before degrading. On the affected LongMemEval-S
  question set this restores query latency (p50/p95 66/87 ms vs 3.2.0's
  118/295) and ingest throughput; the reported hit@5 delta (0.947 → 0.938)
  traces to rank-boundary questions that flip between identical runs, not
  a deterministic ranking change (#1580).

- Fixed `ai-memory run` (and `show`, `continue`, `resume`, `workstreams`,
  `rename-workstream`) failing on Windows Docker installs with "managed
  claude executable `claude` was not found in the host PATH": the PowerShell
  wrapper sent every subcommand into the Linux helper container, which has no
  host CLIs. It now intercepts the same six commands `bin/ai-memory` does and
  runs them through the native Windows client, resolved from
  `AI_MEMORY_NATIVE_BIN` or the documented
  `%LOCALAPPDATA%\Programs\ai-memory` install location, inheriting
  `AI_MEMORY_SERVER_URL` (an explicit value wins) and exiting with the
  child's code. A missing client fails with the documented installer command
  instead of entering the container; the POSIX wrapper's Git Bash refusal
  points at the same installer; and the missing-harness error's Docker
  advice is now OS-aware: on Windows it names the native-client installer
  rather than `ai-memory upgrade`, which in the `.ps1` wrapper only pulls
  the image. Managed launches keep the hook/MCP wiring rendered through the
  container (the wrapper sets `AI_MEMORY_RUN_AUTOWIRE=false` for the
  intercepted commands unless the operator set it). (#1545)

- Corrected four statements in `SECURITY.md` that no longer matched the
  code, plus two clarifications in the same sections (#1561). The
  `AI_MEMORY_ALLOWED_HOSTS` default is `localhost`, `127.0.0.1`, and `::1`;
  request bodies are capped at 10 MB on `/mcp`, `/hook` and `/workstream/*`,
  32 MB on `/admin/*`, and 2 MB elsewhere; the auth ladder is anonymous,
  root bearer, proxy-asserted user, and `aim_` database-user tokens (the
  server itself never validates OIDC tokens, and the doc no longer says it
  does); and the "no per-user or per-project ACLs" claim became the current
  truth about per-project access modes and grants, including that
  proxy-asserted identities are not subject to them. The bearer-check note
  now lists the routes that are public by design (`/healthz`, `/auth/login`,
  `/auth/recovery`, `/favicon.ico`, custom `/web` static assets).
- Completed the egress inventory in `DATA_HANDLING.md` and documented the
  default first-start behavior it omitted (#1560). A default install now
  says plainly that the local embedder downloads its three model files
  (~87 MB, sha256-pinned) from `huggingface.co` in the background on first
  start, that nothing stored is sent, and how to avoid it
  (`embedding_provider = "none"` or offline pre-seeding). The export table
  gained the rows it was missing: the `llm_provider` pipeline (including
  the `codex`, `copilot` and `cursor` CLI-backed providers), the `copilot`
  embedding provider, and `[[admission_webhooks]]`, plus notes on
  `ai-memory upgrade`'s GitHub release query, the OAuth/OIDC login flows,
  and remote `server_url` topologies. `docs/airgapped-install.md`'s
  runtime summary was corrected to match.

## [3.2.0] - 2026-10-21

### Added

- Added a pointer to a session that was cut off without ending, so the next
  harness continues from where the work stopped. A harness stopped by a quota
  limit, a crash or a closed terminal never runs its session end and leaves no
  handoff, so an older handoff or session page used to win. When the newest
  captured work in a project belongs to another of the operator's sessions that
  never ended and left no handoff after that work, session start now adds a
  one-line notice naming that session's agent and id (no captured text) and
  pointing at `memory_read_session_observations`. `memory_briefing` gains
  `recent_sessions` (newest work first, with `ended`, `handed_off` and
  `current`), and `memory_handoff_list` gains `newer_unended_session` when such
  a session is newer than every open handoff. `memory_read_session_observations`
  also accepts a harness's native session id, such as an OpenCode `ses_…` id.
  The routing block and the handoff and retrieval skills tell agents to read
  that session first, and the TypeScript SDK decodes both new fields.

- Added first-party Qwen Code lifecycle and MCP support. `install-mcp --client
  qwen-code` (aliases `qwen`, `qwencode`) writes a Streamable HTTP `httpUrl`
  entry into `~/.qwen/settings.json`; a token-file install gets a stdio
  `mcp-bridge` instead of embedding the bearer. `install-hooks --agent
  qwen-code` merges ten Claude-shaped events (including `PostToolUseFailure`
  and subagent start/stop) as native `ai-memory hook` commands with no script
  bundle. `SessionStart` injects the prior handoff as
  `hookSpecificOutput.additionalContext`; Qwen's own `SessionEnd` closes the
  session. User-prompt capture uses Qwen's provenance-bearing
  `submitted_prompt`, never an automated continuation in `prompt`. Capture
  exclusions cover Qwen's Gemini-like tools. Qwen-only agent backups include
  its settings, both documented global skill roots, `QWEN.md`, and `AGENTS.md`.
  `setup` detects `~/.qwen`. There is no `ai-memory run qwen` adapter. ([#1487](https://github.com/akitaonrails/ai-memory/pull/1487))
- Added zero-LLM substring retrieval for unspaced Han, Kana, and Hangul text.
  Pages and observations gain transactionally maintained derived unigram/bigram
  FTS indexes; existing unicode61 search and ranking remain unchanged for
  Latin-only queries, while CJK matches participate in project, scoped,
  global, temporal, raw-observation, and observation-evidence retrieval.
  Upgraded stores backfill missing derived rows before accepting traffic, and
  compaction rebuilds the auxiliary indexes with the existing FTS set.
  ([#1433](https://github.com/akitaonrails/ai-memory/issues/1433))
- Added a first-party Hermes Agent lifecycle and an `install-mcp --client
  hermes` client. The `hooks:` block `install-hooks --agent hermes` prints now
  also wires `on_session_start`, `pre_llm_call` (the prompt, never the
  conversation history), `on_session_end` as a turn boundary and
  `on_session_finalize` as the session end, and each primary-session
  `pre_llm_call` checks for a pending handoff and brings it into that turn as
  `{"context": ...}`. This includes a resumed native Hermes session. Hermes
  events route by `TERMINAL_CWD` when it names an existing directory (in a
  gateway, for the default profile only), and a delegated child's lifecycle
  events are dropped. When the
  community memory-provider plugin is installed, only the tool events are
  printed. `install-mcp --client hermes` prints an `mcp_servers:` entry for the
  session-less stdio bridge with no token in it, and refuses `--apply` ([#1454](https://github.com/akitaonrails/ai-memory/pull/1454)).
- Added bounded local document extraction to the optional
  `ai-memory-importer` companion. Its dry-run-first `document` command accepts
  UTF-8 text/Markdown, text-layer PDF, DOCX, PPTX, XLSX, VTT, and
  SRT; emits attributed, client-sanitized markdown; caps source, archive,
  extracted text, PDF streams, sheets, and actual XLSX cells; and uses deterministic digest paths plus
  conditional MCP writes for idempotent reruns without overwriting an existing
  foreign page. OCR, images, and raw audio/video remain explicitly out of
  scope.
- Added passive per-workload LLM telemetry to `ai-memory status --json` and
  `GET /admin/status`. The closed workload set covers consolidation, reranking,
  auto-improvement, bootstrap, query answers, lint, profile maintenance, dream
  merges, and experience abstraction, with process-lifetime calls, outcomes,
  latency buckets, coarse token estimates, and provider-reported usage where available.
  It records no prompt or output text and does not change provider/model
  routing; public per-workload profiles remain deferred until measurements
  justify their configuration and authentication surface.
- Added structured pre-rank filters to `memory_query`: case-insensitive
  `kind` and exact-array `tag`, typed `tier`, and literal `path_prefix`.
  Filters apply consistently to project/scopes hybrid streams, cross-project
  global FTS, `as_of` history, supplemental profile hits, and `pin_first`.
  Filtered misses omit raw observations because those rows carry no page
  metadata.
- Added a read-only managed-workstream operations page at
  `/web/workstreams`. On multi-user servers it is root-only; single-operator
  installs retain their existing admin access. The bounded overview orders
  live and interrupted work first and derives `active`, `interrupted`,
  `completed`, and `empty` only from trusted run lifecycle fields and imported
  event counts. It exposes no checkout paths, repository fingerprints, lease
  owners, native session ids, source metadata, or transcript content, and it
  does not broaden checkout-local `resume` discovery.
- Added `ai-memory recent` and `GET /admin/recent` to list the most recently
  updated wiki pages, newest first. The listing is scoped to the current
  project by default (cwd / marker, or `--workspace`/`--project`); `--global`
  covers every project and labels each hit with its workspace and project.
  Each hit carries an RFC 3339 `updated_at` instead of an FTS rank. The admin
  route is root-only on a multi-user server, the same as `/admin/search`.
  ([#1379](https://github.com/akitaonrails/ai-memory/pull/1379))
- Added an explicit `serve --allow-insecure-human-auth` (or
  `AI_MEMORY_ALLOW_INSECURE_HUMAN_AUTH=true`) escape hatch for operators who
  knowingly run password login over plain HTTP on a private LAN.
  It is off by default, does not bypass the separate unauthenticated-exposure
  guard, and prints an unconditional warning that passwords, API credentials,
  session cookies, and memory data cross the network unencrypted. (#1383)
- Added first-party Cline CLI lifecycle and MCP support. `install-hooks
  --agent cline --apply` writes Cline's nine supported event files globally or
  per project, refuses user-owned and symlinked targets, and keeps embedded
  bearer credentials owner-only. `install-mcp --client cline --apply` writes
  Cline's top-level transport fields and explicitly selects Streamable HTTP.
  Detached start hooks recover handoffs through MCP; yolo mode disables hooks.
  Also added `install-mcp --client freebuff --apply`, which registers the
  sessionless stdio bridge in `~/.agents/mcp.json` without starting another
  ai-memory server. (#1335)
- Added `[ingest] drop_events` (env `AI_MEMORY_INGEST__DROP_EVENTS`), an
  opt-in list of hook event kinds the server drops before storing them, next
  to the existing `drop_tool_use_id_prefixes` and `drop_tool_names`. A dropped
  event gets the same 202, `dropped_by_policy` metric and log as the other
  policy drops, before the rate limiter, the ingest semaphore and the
  sanitizer. Subagent classification precedes every id, name, and kind matcher,
  so a matching marked event still seeds tracking for its unmarked tail. The
  default drops nothing. `Config::load` checks each value
  against the typed event kind and rejects unknown kinds and `session-start`
  and `session-end`, which open and close sessions. The motivating case is
  `pre-tool-use`: in one production store about 87% of those observations had
  an empty body, and each pairs with a `post-tool-use` that carries the
  content. With `pre-tool-use` dropped, a session whose only work was a tool
  call that never finished now ends as lifecycle-only. (#1339)
- Added opt-in `[sessions] idle_end_after_hours` (env
  `AI_MEMORY_SESSIONS__IDLE_END_AFTER_HOURS`; default `0`, off; range
  `1..=8760`). When it is set, the `serve` maintenance tick ends open sessions
  with no activity for that many hours, such as a harness that crashed or a
  terminal closed before `SessionEnd` fired. A substantive session gets its
  `sessions/<id>.md` summary page, attributed to the session's owner, and its
  consolidation job. A boundary-only session ends lifecycle-only and releases
  the handoff it had accepted. The tick creates no handoff of its own and skips
  sessions bound to an active managed run. A real `SessionEnd` or checkpoint
  that lands while the tick runs wins, and the tick leaves that session alone.
  `ended_at` is the time of the tick; the session's last activity goes in the
  audit row. (#1338)
- Added first-party DeepSeek Harness (DSH) lifecycle capture. `install-hooks
  --agent dsh` (aliases `deepseek-harness`, `deepseek_harness`) stages the
  new `hooks/dsh` bundle, writes a generated Claude Code `hooks.json`, and
  prints a Cordis patch fragment that mounts DSH's official
  `@deepseek-ai/dsh-hooks-claude-code` bridge on
  `$DSH_HOME/profiles/<profile>/cordis.patch.yml` (the patch file itself is
  never auto-written). DSH sessions are stored as `agent=dsh`, and its bridge
  forwards Claude Code-shaped tool payloads, so `[capture] ignore_paths`
  exclusions apply to its file, search and shell calls (Windows `pwsh`, POSIX
  `bash`) like any other Claude-shaped adapter; the reserved Code Mode
  `run_code` transport that its `headless` profile calls is treated as inline
  program source. The bridge
  delivers exactly seven events (no `PreCompact` or `SessionEnd`) and runs
  `SessionStart` detached, so finished sessions close with
  `finalize-session --agent dsh` and pending handoffs are recovered via
  `memory_handoff_list` / `memory_handoff_accept`. (#1337)
- Added an Antigravity skill root family. `install-skills --agent antigravity`
  (aliases `antigravity-cli`, `agy`; also `install-instructions
  --skills-agent antigravity`) writes the managed Agent Skills to both global
  roots Antigravity reads, `~/.gemini/config/skills` (App and IDE) and
  `~/.gemini/antigravity-cli/skills` (CLI), or to the workspace
  `.agents/skills` with `--scope project`. `ai-memory setup` now uses it for
  Antigravity, which until now got its skills only in `~/.agents/skills`, a
  directory Antigravity does not read globally, and `uninstall --only skills`
  sweeps both roots. MCP-driven routing refresh and `backup-agents` expose and
  preserve the same roots, including the shared project `.agents/skills`.
  (#1357)

- Added a read-only wiki link graph in `/web`. The header **Graph** link opens
  `/web/graph`, a server-rendered map of resolved wikilinks whose endpoints sit
  in different projects, plus a table of those edges. Each project page links
  to `/web/w/<workspace>/<project>/graph`, which shows that project's latest
  unexpired pages and the resolved same-project links between them as an SVG
  and a table. Both pages are HTML with no JavaScript.
  `GET /api/v1/graph` now accepts `workspace` and `project` together to return
  only edges that touch that project (passing only one of them is `400`), and
  `GET /api/v1/workspaces/{workspace}/projects/{project}/graph` returns the
  in-project node and edge lists. A project graph keeps at most 120 pages,
  preferring those with the most same-project neighbours and then the most
  recently updated; the store applies that cap before loading nodes or their
  selected edges into the process. Expired pages stay hidden. An edge still
  requires both ends to be readable. ([#1378](https://github.com/akitaonrails/ai-memory/pull/1378))
- Added Antigravity hook parity with Claude Code and Codex for the `agy` CLI,
  the desktop App and the IDE. `install-hooks --agent antigravity-cli` now
  wires the native `SessionStart`, which injects the handoff as an
  `injectSteps` system message that stays in the conversation, where the
  ephemeral message it replaces was dropped after the first turn.
  `PreInvocation` gets its own `pre-invocation` handler: on builds without
  `SessionStart`, the first turn's call stands in for it, once per
  conversation. The native hook now reads each turn's prompts from the
  conversation's own transcript (`transcriptPath`, only under
  `~/.gemini/<app>/brain/<conversationId>/`, no symlinks out of it, 8 MiB per
  hook and a 100 ms filesystem deadline) and records them as user prompts,
  so summaries and handoffs carry them. A timed-out read leaves its cursor
  untouched and retries on the next hook. A `Stop` that finished the turn
  (`NO_TOOL_CALL` or `model_stop`) with
  `fullyIdle: true` writes a turn checkpoint, the path OpenCode 2 uses: the
  summary page and one handoff are refreshed and the conversation stays open,
  so `finalize-session` is no longer needed for normal use. It remains the
  explicit close, hands the baton over without the 10-minute quiet period,
  queues opt-in consolidation, and skips its `history.jsonl` prompt replay
  for a conversation whose prompts were already captured. Rerun
  `install-hooks --agent antigravity-cli --apply` to add `SessionStart`;
  existing native-hook installs get the prompts and checkpoints without it.
  A turn checkpoint never ends a conversation, even a turn with no captured
  prompt or tool call, so a handoff it claimed at start is never offered
  again; the conversation start is claimed atomically, so a concurrent
  `SessionStart` and first `PreInvocation` cannot both claim a handoff;
  prompt ingest keys include the prompt's time and text, so a rewind that
  reuses step numbers keeps its new prompts; and the transcript is opened
  with `O_NOFOLLOW | O_NONBLOCK` and, on Linux, checked against the opened
  descriptor's real path. (#1416)

### Security
- Updated `rustls-webpki` 0.103.15 → 0.103.16 for
  [RUSTSEC-2026-0382](https://rustsec.org/advisories/RUSTSEC-2026-0382), in
  which certificate verification may accept distrusted intermediates, and
  `webpki-root-certs` 1.0.9 → 1.0.10 for
  [RUSTSEC-2026-0383](https://rustsec.org/advisories/RUSTSEC-2026-0383), whose
  bundled roots still trusted distrusted emSign intermediates. The importer,
  relay and wiki sync companions take the same `rustls-webpki` bump.

### Fixed
- Memory health no longer counts a link from a superseded or TTL-expired page
  version as a reference. A page whose only inbound link was removed by a later
  edit was reported as linked, because the old version's `links` row survives
  the edit and is repointed at the new latest id, so the orphan count and
  detail list disagreed with the page's own backlinks.
  ([#1526](https://github.com/akitaonrails/ai-memory/pull/1526))
- A `title:` or `body:` search filter whose term carries a second colon, such
  as `title:10:30`, now keeps its column. FTS5 read the inner `10` as a column
  name and rejected the whole expression, so the query degraded to the quoted
  bag of words: the filter was dropped and every column was searched for the
  literal word `title`.
  ([#1521](https://github.com/akitaonrails/ai-memory/pull/1521))
- `memory_query` no longer discards `as_of` on a global query. An explicit
  `global` with `as_of` is now refused, as the error message always claimed,
  and a repo on `[recall] default_global` no longer broadens an `as_of` query
  to global and answers it with present-day rows.
  ([#1519](https://github.com/akitaonrails/ai-memory/pull/1519))
- A `429` or `5xx` from a token endpoint is now a transient provider error
  rather than an auth failure. The Copilot token exchange, which GitHub
  rate-limits per account, and the shared `openai-oauth`/OIDC refresh both
  reported throttling as a credential problem, so the fallback chain stopped
  instead of trying the next provider and the operator was told to log in
  again for a grant that was never rejected.
  ([#1520](https://github.com/akitaonrails/ai-memory/pull/1520))
- The Gemini embedder now cuts a long input to the same 8 KB head as the
  OpenAI, Copilot and local embedders. It sent the whole page, while the
  default `gemini-embedding-001` takes at most 2,048 input tokens, and a
  refused page embedding is only logged, so a long page could end up with no
  vector. Voyage is unchanged: its API shortens an over-long input itself.
  ([#1513](https://github.com/akitaonrails/ai-memory/pull/1513))
- `memory_auto_improve` now reports an exhausted implicit queue (every
  completed session already has a review run) as invalid params instead of an
  internal error, matching `memory_consolidate` for the same dead end. A client
  no longer reads the routine end of the queue as a server fault and retries it.
  ([#1518](https://github.com/akitaonrails/ai-memory/pull/1518))
- The wiki's git objects and refs are now synced to disk. libgit2 renamed them
  into place without fsync, so a power loss could keep a ref naming a commit
  whose object was never written, and every later checkpoint failed. Every
  repository handle ai-memory opens now turns on `core.fsyncObjectFiles` from
  `.git/ai-memory.gitconfig`, a file only libgit2 reads, so `.git/config` is
  untouched and the git CLI shows no deprecation warning; an explicit `false`
  in `.git/config` is kept. Startup logs an `ERROR` when `HEAD` does not
  resolve to a readable commit, and a failed bootstrap auto-commit is logged
  instead of dropped. `docs/lifecycle-ops.md` describes the repair for a
  history already damaged.
  ([#1511](https://github.com/akitaonrails/ai-memory/issues/1511))
- `memory_read_session_observations` without a `session_id` now reads the
  session with the newest captured work instead of the newest one that ended.
  A harness cut off without ending (a quota limit, an aborted turn, a crash)
  never ends its session, so the agent taking its work over used to get some
  older session, often from another checkout. The default now skips the
  caller's own session, prefers a session in the caller's cwd, and falls back
  to the latest completed session only when nothing worked in the last 30
  days. It stays owner-filtered and bound to the resolved project. (#1512)
- A server whose hook router could not read an event's working directory no
  longer stops answering. Resolving a new cwd runs git discovery on it, and on
  macOS a LaunchAgent binary without Full Disk Access can block indefinitely
  on a protected folder or an external volume; that `open()` ran on an async
  worker and took the HTTP accept loop down with it, so `/mcp`, `/hook` and
  `/web` timed out while the hook spool grew. Those probes now run on the
  blocking pool behind four permits and a 2-second deadline, and an event whose
  cwd cannot be read in time is dropped with a warning instead of stalling the
  server or being routed on a guess. `docs/macos.md` now explains the Full Disk
  Access grant. (#1514)
- Cold-cluster dedup (A3) and the opt-in dream pass (B2) now merge a cold set
  of exactly `min_pts` near-duplicates. The adaptive eps returned nothing when
  the cold set had no more points than the density floor, so with the default
  `min_pts = 2` a lone pair of near-identical cold pages was never merged,
  while the same pair next to any unrelated third cold page was. The
  conservative `max_eps` ceiling still decides whether a pair is close enough
  to merge.
  ([#1528](https://github.com/akitaonrails/ai-memory/pull/1528))
- Reserved local-embedding capacity for interactive search queries instead of
  allowing concurrent page writes and backfill work to occupy every inference
  slot. Excess queries fall back immediately to non-vector retrieval, and a
  cancelled request retains its slot until its non-cancellable CPU inference
  actually ends. An opt-in real-model contention probe records idle,
  unbounded-load, and bounded-load p50/p95 query latency; hosted embedding
  providers are unchanged.
- A resumed session that had already ended (`claude --resume` after a clean
  exit, for example) now still gets its session-start context. An ended
  session may not take a handoff, and that refused claim used to fail the whole
  session-start fetch whenever any handoff was open, so the session started
  with no profile digest, brief or inbox notice at all. The refusal now costs
  only the claim, and the handoff stays open.
- The pre-migration backup archive is now flushed and fsynced, along with its
  directory entry, before it is verified. The buffered tail of the archive was
  written when the writer was dropped, which discarded any error such as a full
  disk, and the file was never put on stable storage, while the verify pass
  re-read it from the page cache and cleared a destructive in-place migration
  to run. ([#1525](https://github.com/akitaonrails/ai-memory/pull/1525))
- Wiki commits no longer stage a write that is still in flight. A batch write
  keeps one `.ai-memory-tmp.` staging file per page on disk across an await,
  and auto-commit does not hold the mutation lock, so a checkpoint landing in
  that window committed page bodies that were never installed, and a batch
  that then failed left the rolled-back content in wiki history. A page parked
  under `.ai-memory-delete.` during a delete, or under
  `.ai-memory-tmp.move-session.` during a session move, is left out the same
  way. ([#1524](https://github.com/akitaonrails/ai-memory/pull/1524))
- The `/hook` ingress now skips a leading UTF-8 byte-order mark, as the native
  hook client already did. Some PowerShell pipelines add that marker when
  writing to a native process, and the POSIX shell hook bundle forwards the
  payload byte for byte, so such an event was answered with 400 and lost
  without notice. `ai-memory-relay enqueue --file` skips the marker too.
  ([#1523](https://github.com/akitaonrails/ai-memory/pull/1523))
- The POSIX shell hook bundle, the PowerShell bundle under PowerShell 7 and the
  generated TypeScript integrations under Bun (OpenCode) no longer send
  their requests through an environment proxy (`http_proxy`, `HTTPS_PROXY`,
  `ALL_PROXY`), as the native hook client and the bridge already did. In a
  sandbox that exports a proxy with an empty `NO_PROXY`, the filtering proxy
  answered the loopback event POST with a 4xx, which the hooks treat as a
  permanent rejection, so the observation was dropped instead of spooled and a
  resuming session got no handoff. A server reachable only through a forward
  proxy needs a direct route; see `docs/https-via-proxy.md`.
  ([#1517](https://github.com/akitaonrails/ai-memory/pull/1517))

- `mcp-bridge` and the `setup` self-check no longer send requests to the
  server through `HTTP_PROXY`, `HTTPS_PROXY` or `ALL_PROXY`, as the hooks
  already did. A sandbox such as ai-jail exports a proxy with an empty
  `NO_PROXY`, and its filtering proxy answered the bridge's loopback
  `initialize` with 405, so Claude Code reported `CONNECTION_CLOSED`.
  ([#1504](https://github.com/akitaonrails/ai-memory/pull/1504))

- Bound native API-key hashes to their configured pepper with a persisted
  Argon2id verifier. A restored database with existing keys now refuses to
  serve under a different `[auth].token_pepper` instead of silently making
  every key return 401; pepper rotation remains allowed while no keys exist.
  A pre-verifier backup containing keys fails restore until the operator
  supplies the original pepper and explicitly confirms it with
  `--accept-legacy-api-key-pepper`.
  ([#1495](https://github.com/akitaonrails/ai-memory/issues/1495))

- Defined `ai-memory backup` as an online data snapshot rather than a complete
  host image, documented the separately protected config, root credentials and
  raw ledgers a host move may require, and corrected the missing-token startup
  remedy so it no longer implies the snapshot contains `auth-tokens/`.
  ([#1494](https://github.com/akitaonrails/ai-memory/issues/1494))

- Accepted the exact CRLF migration checksums written by Windows-native
  releases before v3.1.2 and replaced them transactionally with the current
  LF checksums before strict migration validation. Unknown migration changes
  still fail closed. Bare hook reinstallation also preserves the Windows
  exec-form `--capture-assistant` opt-in instead of looking only inside the
  command string. ([#1499](https://github.com/akitaonrails/ai-memory/issues/1499))

- Held `ai-memory run` heartbeat notices while the harness owns the terminal
  and printed them after it exits, so a server outage no longer writes into the
  harness TUI. Only the first and latest notices are replayed, with a count of
  the rest. A transport outage that changes into a server-side lease rejection
  is reported as a new state instead of being hidden as the same failure.
  ([#1500](https://github.com/akitaonrails/ai-memory/issues/1500))

- Dropped stopwords from the quoted bag of words a search falls back to when
  its text looks like FTS5 syntax but does not parse, such as a question
  ending in `(prod)`. The fallback OR-joined `what`, `is`, `the` and `of`
  with the content words; it now filters through the configured
  `[search.fts] stopwords` list like a bare query, keeps the words the user
  quoted, and keeps every word when all of them are stopwords.

- Corrected `docs/lifecycle-ops.md` on two points. The `move-project` merge
  drops everything the source project owns, the same set `purge-project`
  deletes. This includes managed workstreams, cross-project messages,
  auto-improvement and profile-harvest state, consolidation jobs, ingest keys,
  entities, page feedback, per-session purge tombstones and project grants as well as
  sessions, observations and handoffs. The `400` for sending both a project
  name and an id, or neither, applies to the admin endpoints; the CLI resolves
  a missing project from the marker, the git remote, then the directory name.
  ([#1493](https://github.com/akitaonrails/ai-memory/issues/1493))

- Named the install's data dir in the `mcp-bridge` entries `install-mcp`
  writes for Claude Code and the session-less stdio bridge when the install
  was given one (`--data-dir`, `AI_MEMORY_DATA_DIR` or `data_dir` in the
  config), as Muse's entry and the install's hooks already did. The bridge
  read the default data dir's config and token instead, so on a host whose
  server uses the default data dir it authenticated with the server's root
  bearer.
  ([#1489](https://github.com/akitaonrails/ai-memory/issues/1489))

- Let `ai-memory mcp-bridge` send the key `install-hooks --apply --auth-token`
  stored in `<data_dir>/auth-token` when no bearer is configured, ahead of the
  loopback root token discovery, so a remote
  client whose hooks hold a native API key wires the MCP bridge without
  copying the key. `install-mcp --apply --auth-token` now stores the key there
  for the Claude Code (`--session-aware`) and Muse bridge entries and leaves
  it out of the harness config, where it outlived a key rotation; existing
  entries keep working. `uninstall --only hooks` keeps the stored key while
  such a bridge entry remains. ([#1490](https://github.com/akitaonrails/ai-memory/issues/1490))

- Kept the bridge from sending a discovered root key to a non-loopback
  server, rejected a malformed stored user key instead of falling through to
  root, made failed installs roll back newly stored credentials, and included
  the absolute data dir in Claude Code's printed session-aware command as well
  as its JSON entry.
  ([#1490](https://github.com/akitaonrails/ai-memory/issues/1490))

- Moved the commented `[run.profiles.work.env]` and `[ingest]` examples in the
  default config, the `config.toml` that `ai-memory init` writes and the
  native packages install, below its top-level keys. A TOML table header owns
  every key after it, so uncommenting one of those tables and a top-level
  example below it, such as `reranker`, `capture_assistant` or
  `gemini_safe_schemas`, put that key inside the table: `[ingest]` ignored it
  without a warning, and the run profile's env map either failed the config
  load or exported the key to the harness. A config written by an earlier
  release keeps its layout; move an uncommented table there below the last
  top-level key.
  ([#1506](https://github.com/akitaonrails/ai-memory/issues/1506))

- Kept the user PATH's `%VAR%` entries and its `REG_EXPAND_SZ` type when
  `install.ps1` and the desktop installer add their directory to it, and in
  the manual PATH steps in `docs/windows.md`. They read the value with
  `[Environment]::GetEnvironmentVariable`, which expands every variable, and
  wrote it back with `SetEnvironmentVariable`, which stores it as `REG_SZ`.
  An entry such as `%JAVA_HOME%\bin` stopped following its variable, and one
  whose variable the installer did not have stayed as literal text that
  Windows never expands. A PATH an earlier install already rewrote keeps its
  expanded entries.
  ([#1509](https://github.com/akitaonrails/ai-memory/issues/1509))

- A tool hook for an MCP tool now keeps the tool's identity. Claude Code, Codex
  and Hermes Agent name such a call `mcp__<server>__<tool>`; it stays in the
  `unknown` family, so its arguments and result are still never stored, but the
  observation now adds `mcp_server` and `mcp_tool` lines when the name is at
  most 64 ASCII letters, digits, `_` or `-`. Before, a session's MCP calls
  were recorded only as `tool unknown`.
  ([#1522](https://github.com/akitaonrails/ai-memory/issues/1522))

## [3.1.2] - 2026-10-20

### Fixed
- Reported appended and removed lines in wiki sync conflict summaries, with
  an explicit end-of-file marker instead of line 0 and matching previews.
  ([#1477](https://github.com/akitaonrails/ai-memory/issues/1477))
- Accepted ordinary absolute and relative Windows destination paths in the
  wiki sync companion while still refusing directory junctions and symlinks.
  ([#1476](https://github.com/akitaonrails/ai-memory/issues/1476))
- Preserved dotted Windows harness names when resolving PATHEXT wrappers, so a
  command such as `agent.tool` launches `agent.tool.cmd` rather than `agent.cmd`.
  ([#1475](https://github.com/akitaonrails/ai-memory/pull/1475))
- Corrected Pi MCP/setup-agent guidance to name `ai-memory-pi.ts`, described
  its location when `PI_CODING_AGENT_DIR` is set, and corrected OMP's
  setup-agent hint to name `ai-memory-omp.ts`.
  ([#1446](https://github.com/akitaonrails/ai-memory/pull/1446))
- Launched the wrapper executable named by a `claude*` harness spelling
  (`ai-memory run claude-glm`) when it is on the launch `PATH` and no
  `--executable` is given, instead of silently starting plain `claude` on the
  wrong account. When no such executable exists, `run` now prints a warning
  and still starts `claude`. An explicit `--executable` still wins.
  ([#1486](https://github.com/akitaonrails/ai-memory/pull/1486))
- Routed OpenCode's `claude-haiku-5-5` through the Anthropic Messages API for
  both Go and Zen instead of the unsupported Chat Completions protocol.
  ([#1470](https://github.com/akitaonrails/ai-memory/issues/1470))
- Ignored a UTF-8 byte-order mark at the start of `run --env-file` input so
  the first environment variable keeps its intended name.
  ([#1465](https://github.com/akitaonrails/ai-memory/pull/1465))
- Invoked GitHub Copilot CLI's native Windows lifecycle commands with
  PowerShell's call operator. Quoted `ai-memory.exe` paths now execute instead
  of producing a parser error that made fail-closed pre-tool hooks deny every
  tool call. ([#1462](https://github.com/akitaonrails/ai-memory/issues/1462))
- Repaired the exact migration checksum recorded by v2.2.1 for the original
  V62 page-window migration before running strict migration validation. This
  removes the false divergence error on every upgraded-server start while
  keeping unknown migration edits fatal. CI now rejects changes to migration
  files already present on a PR's base branch.
  ([#1443](https://github.com/akitaonrails/ai-memory/issues/1443))
- Kept the A2 compaction footer out of SessionStart excerpts for pages with
  CRLF line endings, matching the existing LF behavior.
  ([#1474](https://github.com/akitaonrails/ai-memory/pull/1474))
- Sent `response_format=json_schema` for structured OpenCode Chat Completions
  calls, with the existing tolerant fallback for models that reject it, so
  `memory_query answer=true` no longer receives unstructured prose by default.
  ([#1441](https://github.com/akitaonrails/ai-memory/issues/1441))
- Preserved third-party commands that share an event matcher group with an
  ai-memory hook when `install-hooks` reapplies or removes its own entry.
  ([#1453](https://github.com/akitaonrails/ai-memory/pull/1453))
- Accepted a UTF-8 byte-order mark before imported page frontmatter in the
  wiki sync companion.
  ([#1452](https://github.com/akitaonrails/ai-memory/pull/1452))
- Skipped H1-like comment lines inside fenced code when the importer derives
  page titles, including AgentMemory vault imports.
  ([#1451](https://github.com/akitaonrails/ai-memory/pull/1451))
- Recognized importer frontmatter whose closing fence is the final line of a
  file without a trailing newline.
  ([#1450](https://github.com/akitaonrails/ai-memory/pull/1450))
- Encoded spaces as `%20` instead of `+` in importer URL path segments,
  preserving workspace, project, and page names that contain spaces.
  ([#1449](https://github.com/akitaonrails/ai-memory/pull/1449))
- Recognized exclamation-mark punctuation in short automatic-handoff
  acknowledgments such as `thanks!` and `perfect!`.
  ([#1448](https://github.com/akitaonrails/ai-memory/pull/1448))
- Treated a blank `session_id` as omitted when starting an automatic
  improvement review, matching the other session-scoped MCP tools.
  ([#1447](https://github.com/akitaonrails/ai-memory/pull/1447))
- Returned MCP `invalid_params` for caller-supplied invalid page paths, tiers,
  and scopes instead of misreporting them as internal server errors.
  ([#1445](https://github.com/akitaonrails/ai-memory/pull/1445))
- Parsed an empty Markdown frontmatter block (`---` followed immediately by
  its closing fence) as frontmatter instead of folding it and later thematic
  breaks into the page body. ([#1444](https://github.com/akitaonrails/ai-memory/pull/1444))
- Kept hook events whose JSON payload contains half of a UTF-16 surrogate pair
  as a `\u` escape, such as tool output cut in the middle of an emoji. Native,
  shell, PowerShell and direct hook clients now share the bounded server-side
  repair, replacing the unpaired escape with U+FFFD instead of dropping the
  whole event.
  ([#1432](https://github.com/akitaonrails/ai-memory/pull/1432))
- Model-produced page paths are now cleaned of the remaining shapes `ensure_portable`
  refuses, a component ending in a dot or space and a DOS device name like `aux.md`,
  so one such path no longer aborts every page in a consolidation or bootstrap batch.
  ([#1430](https://github.com/akitaonrails/ai-memory/pull/1430))
- Preserved FTS5 column filters inside parenthesized groups, so queries such
  as `(title:handoff)` no longer broaden into a search for the literal word
  `title` across every indexed field. ([#1442](https://github.com/akitaonrails/ai-memory/pull/1442))
- Revalidated session-purge tombstones inside the reindex write transaction,
  preventing a queued watcher update from recreating a deleted summary after
  file cleanup failed. Kept surviving manual replacements at the same path
  editable through the watcher (#1439).
- Added exact hover timestamps to `/web` page metadata, made the OKF upgrade
  dialog keyboard accessible, and added a labelled main-navigation landmark
  with current-page state and narrow-screen wrapping.
  ([#1391](https://github.com/akitaonrails/ai-memory/pull/1391),
  [#1392](https://github.com/akitaonrails/ai-memory/pull/1392),
  [#1393](https://github.com/akitaonrails/ai-memory/pull/1393))
- Made guarded admin routes treat an omitted `confirm` as `false`, returning
  the documented 400 response without performing the operation.
  ([#1394](https://github.com/akitaonrails/ai-memory/pull/1394))
- Retried OpenAI-style embedding requests on HTTP 503 as well as 429, honored
  bounded whole-second `Retry-After` values, and made `ai-memory embed` fail
  after printing a report that contains failed pages.
  ([#1397](https://github.com/akitaonrails/ai-memory/pull/1397))
- Made pending-write diffs return an internal error when the existing page
  cannot be read instead of presenting an update as a new page.
  ([#1399](https://github.com/akitaonrails/ai-memory/pull/1399))
- Refused page-path components over 255 UTF-8 bytes and additional Windows DOS
  device spellings, while keeping existing non-portable pages readable.
  ([#1400](https://github.com/akitaonrails/ai-memory/pull/1400),
  [#1407](https://github.com/akitaonrails/ai-memory/pull/1407))
- Recognized frontmatter whose closing fence is at end of file, ignored H1-like
  comments inside fenced code when deriving titles, and gave empty exported
  wikilink labels their target as visible text.
  ([#1402](https://github.com/akitaonrails/ai-memory/pull/1402),
  [#1403](https://github.com/akitaonrails/ai-memory/pull/1403),
  [#1419](https://github.com/akitaonrails/ai-memory/pull/1419))
- Preserved FTS5 prefix operators and `title:` / `body:` filters on punctuated
  terms, and stripped managed-workstream column prefixes only at word starts.
  ([#1404](https://github.com/akitaonrails/ai-memory/pull/1404),
  [#1405](https://github.com/akitaonrails/ai-memory/pull/1405),
  [#1406](https://github.com/akitaonrails/ai-memory/pull/1406))
- Stripped reasoning that ends in a bare closing tag from OpenAI-compatible
  structured responses and found Cursor Agent JSON inside bracketed prose.
  ([#1408](https://github.com/akitaonrails/ai-memory/pull/1408),
  [#1409](https://github.com/akitaonrails/ai-memory/pull/1409))
- Matched automatic-handoff acknowledgments as whole phrases, treated Windows
  drive roots as broad session anchors, preserved Antigravity output around
  invalid UTF-8 bytes, and stopped repeating the last prompt in automatic
  handoffs.
  ([#1410](https://github.com/akitaonrails/ai-memory/pull/1410),
  [#1411](https://github.com/akitaonrails/ai-memory/pull/1411),
  [#1412](https://github.com/akitaonrails/ai-memory/pull/1412),
  [#1418](https://github.com/akitaonrails/ai-memory/pull/1418))
- Returned `invalid params` for malformed handoff and message ids and accepted
  surrounding whitespace consistently on handoff cancellation.
  ([#1413](https://github.com/akitaonrails/ai-memory/pull/1413))
- Fixed A2 compaction summaries when a heading directly precedes the first
  paragraph or the page uses CRLF line endings.
  ([#1414](https://github.com/akitaonrails/ai-memory/pull/1414))
- Excluded TTL-expired pages from cross-project degree metrics, memory-health
  counts and details, and project/workspace page-count and timestamp summaries.
  ([#1422](https://github.com/akitaonrails/ai-memory/pull/1422),
  [#1423](https://github.com/akitaonrails/ai-memory/pull/1423),
  [#1426](https://github.com/akitaonrails/ai-memory/pull/1426))
- Stopped LLM provider and embedder requests from following a redirect to
  another origin. reqwest drops `Authorization` on a cross-host hop but keeps
  every other header, so `x-api-key`, `x-goog-api-key` and operator headers
  from `llm_headers` reached whatever host a configured endpoint redirected
  to. Redirects inside the same origin still work; one that changes scheme,
  host or port now fails the request and names the origin it pointed at.
  ([#1396](https://github.com/akitaonrails/ai-memory/pull/1396))
- Required Write access before a session start records a project's `[profile]`
  `profile_contribute` / `profile_consume` flags. A Read-only viewer's explicit
  values now only narrow its own session instead of changing the flags for every
  operator in the project.
  ([#1421](https://github.com/akitaonrails/ai-memory/pull/1421))
- Stopped the server from opening files named in a hook payload. Antigravity
  step-log enrichment now runs only in the client-side `ai-memory hook`; the
  `/hook` and `/hook/batch` ingest paths store the `tool_response` the client
  sent and never read `artifactDirectoryPath` or `transcriptPath` locations
  on the server's own disk.
  ([#1420](https://github.com/akitaonrails/ai-memory/pull/1420))
- Fixed `memory_lint` reporting findings for TTL-expired pages. The lint pass
  now omits expired pages before evaluating episodic staleness, rule suggestions,
  duplicate titles, and vector or LLM contradiction candidates, preventing
  findings for expired pages that are pending forget-sweep deletion.
  ([#1390](https://github.com/akitaonrails/ai-memory/pull/1390))
- Fixed curator reporting TTL-expired pages as cold episodic candidates,
  stale slots, or title collisions. The curator now filters out expired pages
  before evaluating episodic retention scores, and uses `list_unexpired_pages`
  when evaluating slot staleness and title uniqueness.
  ([#1389](https://github.com/akitaonrails/ai-memory/pull/1389))
- Resolved percent-encoded ordinary Markdown link paths before indexing and web-route encoding, preserving spaces and Unicode filenames without double decoding or changing project scope. ([#1382](https://github.com/akitaonrails/ai-memory/pull/1382))
- Encoded a literal `%` in an exported wikilink target as `%25`, so an OKF
  bundle's Markdown link still resolves to the same literal page path.
  ([#1456](https://github.com/akitaonrails/ai-memory/pull/1456))
- Preserved indexed Markdown links with escaped or nested brackets in their labels, including links exported in OKF bundles and reindexed after import. ([#1380](https://github.com/akitaonrails/ai-memory/pull/1380))
- Fixed `open_feedback_findings` reporting feedback attached to TTL-expired
  pages. The store query now filters out expired page targets against the
  current timestamp, preventing `memory_lint` from emitting `feedback_flagged`
  findings for expired pages that are pending forget-sweep deletion.
  ([#1388](https://github.com/akitaonrails/ai-memory/pull/1388))
- Fixed `existing_latest_paths` ignoring page TTL expiration. The query now
  filters out expired pages against the current timestamp, preventing the
  consolidation link guard from keeping wikilinks or typed relations targeting
  expired pages that are pending forget-sweep deletion.
  ([#1387](https://github.com/akitaonrails/ai-memory/pull/1387))
- Fixed `page_belief_inputs` counting contradictions against TTL-expired target
  pages as active live contradictions. When a page declares a `contradicts`
  relation to a target whose `expires_at` TTL has passed, the declaration is
  stale and must not weaken belief strength or reduce confidence in retrieval
  ranking. `contradiction_sql` now applies the `not_expired` guard on the target
  page, aligning belief input aggregation with the lint's resolved/stale split.
  ([#1386](https://github.com/akitaonrails/ai-memory/pull/1386))
- Stopped the LLM contradiction pass from auditing its previous
  `_lint/report.md` as a knowledge page, which could recycle stale findings or
  displace a real page from the bounded prompt. ([#1455](https://github.com/akitaonrails/ai-memory/pull/1455))
- Kept the previous backup or OKF export intact when an archive download is interrupted, and publish completed downloads atomically. Successful downloads replace destination symlinks with private files rather than changing their targets or inheriting their permissions. ([#1381](https://github.com/akitaonrails/ai-memory/pull/1381))
- Read a first-line `.ai-memory.toml` scope key, flag, or `aliases`
  declaration when the marker starts with a UTF-8 BOM, in both native and
  legacy POSIX hook routing. ([#1457](https://github.com/akitaonrails/ai-memory/pull/1457))
- Counted a latest page whose only stored vector belongs to another provider,
  model, or dimension as missing an embedding in `ai-memory status` and the
  web `/health` page, so the count no longer reads zero after an
  embedding-model switch.
  ([#1431](https://github.com/akitaonrails/ai-memory/pull/1431))
- Bounded free-text search before the FTS5 parser sees it. A query of 100k
  distinct terms spent ~17.5 s in query preparation alone (and a ~500 KB
  document ~59 s end to end), and a NUL byte reached the phrase parser as
  end-of-input, surfacing `sqlite: unterminated string` as an internal error
  instead of a result. Query text is now folded (NUL becomes a space) and cut
  to the first 4 KiB on a UTF-8 boundary; ordinary queries are unchanged.
  ([#1434](https://github.com/akitaonrails/ai-memory/issues/1434))
- Fixed generated OKF directory indexes so names containing spaces, Markdown
  punctuation, literal URL delimiters, or Unicode remain readable, clickable
  links in exports and newly generated migration indexes.
  ([#1438](https://github.com/akitaonrails/ai-memory/pull/1438))
- Made the SQLite writer wait out the 5-second busy timeout when another
  process holds the database, such as an external `wal_checkpoint`, instead
  of failing hook ingestion at once with "database is locked".
  ([#1460](https://github.com/akitaonrails/ai-memory/pull/1460))
- Retried the Google, Copilot and Voyage embedders on HTTP 503 as well as 429,
  with the bounded whole-second `Retry-After` policy the OpenAI-style
  embedders already use. A brief provider overload no longer fails backfill
  pages, inline page embeds or query vectors. Voyage previously did not retry
  at all.
  ([#1466](https://github.com/akitaonrails/ai-memory/issues/1466))
- Returned MCP `invalid_params` from `memory_query` for conflicting
  `global`, `scopes`, `workspace`/`project` and `as_of` arguments and for an
  `as_of` that is not an ISO-8601 instant, instead of misreporting them as
  internal server errors.
  ([#1468](https://github.com/akitaonrails/ai-memory/issues/1468))
- Built the web UI's templates without askama's `config` feature, which only
  reads an `askama.toml` that ai-memory does not have. The unmaintained
  `basic-toml` (RUSTSEC-2026-0374) is no longer a dependency, and templates
  render as before. ([#1482](https://github.com/akitaonrails/ai-memory/issues/1482))
- Copied the release into place in `install.ps1` instead of moving it, so an
  antivirus scan that still holds the just-verified `ai-memory.exe` no longer
  stops a Windows install with "the process cannot access the file because it
  is being used by another process".
  ([#1480](https://github.com/akitaonrails/ai-memory/issues/1480))
- Invoked Gemini CLI's native Windows lifecycle commands with PowerShell's
  call operator. Gemini CLI 0.23.0 and later run hook commands through
  PowerShell, where the quoted `ai-memory.exe` path failed to parse, so every
  hook exited with an error and the session captured nothing.
  ([#1484](https://github.com/akitaonrails/ai-memory/issues/1484))

## [3.1.1] - 2026-10-17

### Fixed
- Prevented the Windows executable from overflowing its small default main
  thread stack as the async CLI command tree grows. The top-level dispatch now
  runs on an explicitly sized stack on Windows; the native Windows suite had
  reached the point where every integration test that launched `ai-memory`
  aborted before handling its command.
- Fixed native hook events getting stranded forever when a harness killed the
  process after the spool file was synced but before its atomic rename. A later
  drain adopts complete, valid `*.json.tmp` entries after a five-minute grace
  period and removes malformed old remnants. Claude Code settings installs now
  give `SessionEnd` a 15-second timeout instead of its 1.5-second default budget;
  plugin hooks rely on recovery because Claude does not let plugin timeouts
  raise that budget. (#1377)
- Hardened OIDC credential transport after CodeQL alert #176: the shared
  refresh-grant sink now requires a typed TLS-or-loopback endpoint, and device
  authorization and token polling revalidate their endpoints immediately
  before each request. A caller-mutated discovery object can no longer bypass
  the login-time HTTPS check.
- On Windows, `setup` now starts the logon host with a plain executable path,
  and the host passes plain drive/UNC data-directory and config arguments to the
  supervisor and server it launches, instead of the `\\?\` verbatim prefix a
  canonical path carries. The `Run` value was already plain (3.1.0); this covers
  the command lines built from `current_exe()` and the canonical data dir. This
  path cleanup does not by itself resolve Bitdefender's behavioral detection.
  (#1280)
- Fixed an explicit `llm_base_url` (or `AI_MEMORY_LLM_BASE_URL`) being dropped
  for the `anthropic` and `openai` providers. Config resolved the override for
  every provider, as documented, but the provider factory never applied it to
  those two, so requests and the API key went straight to api.anthropic.com or
  api.openai.com with nothing in the log. A gateway or reverse proxy set in front
  of either vendor now receives the traffic. The docs now name the backends that
  take no override: the ChatGPT backend behind `openai-oauth` and `codex`, and
  `cursor`'s CLI. (#1347)
- Corrected the `ExtractionState::NotApplicable` documentation and aligned the
  generated OpenCode capture policy with the native evaluator: only an active
  policy dropping a search/list tool reports `not-applicable`; an invalid
  policy reports `extracted`. `ai-memory hook --check-capture` also uses
  `not-applicable` when no policy was evaluated. (#1352)
- `ai-memory auth login openai-oauth` and `auth login copilot` no longer print
  a failed endpoint's whole response body. Error bodies are bounded, scrubbed
  of secrets and terminal control sequences, then capped for display; provider
  errors, including OIDC login and refresh, use the same ordering so a secret
  at the display boundary is still redacted. (#1359)
- Fixed OIDC device login and refresh sending credential-bearing requests to
  non-TLS endpoints. Issuers and advertised or persisted device/token endpoints
  must now use `https` outside loopback, and authentication requests do not
  follow redirects. Plain `http` remains available for local test issuers on
  `localhost`, `127.0.0.1` and `::1`. (#1354)
- Fixed `install-instructions` printing a false "Claude Code reads <file> instead
  of AGENTS.md" note when `$HOME` is reached through a symlink. The home
  `.claude/CLAUDE.md` skip now compares with the same canonicalising
  `paths_match` helper the import check uses, so a symlinked home matches its
  resolved path. (#1345)
- Corrected stale claims in `docs/comparison.md` and `docs/competitive-parity.md`
  that said Windows has no service step and the Windows install is experimental.
  The 3.1 `install.ps1` + `setup` Windows service step is shipped production,
  not experimental; the "3.0 (unreleased)" observation-stream note is corrected
  to reflect the released 3.0 line. (#1271)
- Made the executable auto-improvement eval policy server-owned. Manual CLI and
  HTTP reviews now use `[auto_improve.eval]` from the server process, and legacy
  requests that try to supply an `eval` object fail closed with an upgrade
  message.
- Made managed cross-harness continuation survive quota exhaustion without a
  voluntary handoff. The startup packet now places its server-authored resume
  directive outside the untrusted transcript fence, and refreshed
  `CLAUDE.md` / `AGENTS.md` routing tells an incoming agent that "continue",
  "resume", and "pick up where we left off" must consult the private
  `AI_MEMORY_PREVIOUS_SESSION_HISTORY` dossier when the managed-run variables
  are present. The dossier remains untrusted evidence and stays local to the
  launcher machine.
- Fixed unbounded memory use in consolidation and auto-improve for long
  sessions: both paths now read a bounded projection of the session's
  observations instead of loading every row, keeping the LLM input
  byte-identical. Sessions with no observations in the consolidator's target
  scope (purged or foreign) are refused before any work, exactly as empty
  sessions were before. (#1363)
- Fixed the session page's uncapped `## Prompts` list. Above 500 prompts the
  page now lists the first 250 titles and the last 250, numbered by their real
  position, with one line between them saying how many were left out. The
  store reads at most 500 titles for it, and the page's prompt count and the
  digest stats still report the true total. (#1349)
- Fixed auto-improve approvals that failed because a `reject`-policy admission
  webhook was unreachable, timed out, rate-limited or answered 5xx being
  stored as rejections. The proposal is still marked `failed`, but the outage
  no longer enters the rejection buffer, so later reviews are not told to
  avoid a proposal nobody refused and rejection telemetry counts only real
  refusals. (#1358)
- Fixed consolidation persisting non-page `relations:` targets in YAML
  frontmatter on disk. Raw titles containing dots, directory paths, or stemless
  `.md` strings in `relations:` were previously written into frontmatter and
  retained by `prune_relations` when `extract_relation_links` returned an empty
  list, causing the wiki watcher to emit repeated warnings on every
  reconciliation pass. Targets are now validated through `extract_relation_links`
  before frontmatter assembly and during relation pruning. (#1353, #1366)
- Consolidation now also drops well-shaped same-project `relations:` targets
  that name no existing page. Relations among pages in the same atomic batch
  remain valid, and ordinary same-project body wikilinks may still point to a
  page that will be written later. (#1353)
- Verified target latest status and expiration in
  `ReaderPool::contradiction_edges`, so a contradiction pointing at a
  tombstoned or expired page is reported as unresolved instead of active, and
  expired source pages do not emit contradiction findings. (#1367)
- Verified target latest status and expiration in
  `ReaderPool::dangling_cross_project_links`, so cross-project links to
  tombstoned or expired pages are reported as dangling instead of resolved,
  and expired source pages do not emit dangling link findings. (#1368)
- Fixed the `/web` project tree and its recent-activity list, the namespace
  listing, and the `/api/v1` `pages` list and legacy `recent` array showing
  pages whose `expires_at` TTL had passed, which search, `memory_recent`, the
  incremental `recent` form and page history already hid. A project move and
  the curator still see every current page, and an exact-path read of an
  expired page still answers. (#1369)
- Fixed `memory_read_page` returning a page whose `expires_at` TTL had passed
  with nothing to say so. The TTL design keeps an exact-path read answering for
  such a page while `memory_query`, `memory_recent` and the briefing hide it,
  and promised the response would carry `expired: true`; the flag was never
  written. The response now carries `expired: true` for an expired page, on
  both the markdown and the DB-fallback branch, and is unchanged for a live
  one. (#1371)
- Fixed the `/web` page view showing a page whose `expires_at` TTL had passed
  exactly like a live one, although search and the project listings leave such
  a page out. The metadata row now carries an `expired` badge beside the tier
  and kind; a live page renders as before. (#1372)
- Fixed `GET /admin/read-page` and `ai-memory read-page` returning a page whose
  `expires_at` TTL had passed with nothing to say so, although `search` no
  longer lists such a page. The response now carries `expired: true` for an
  expired page, on both the markdown and the DB-fallback branch, and
  `read-page` prints an `expired: true` line (the field also appears in
  `--json`); a live page's output is unchanged. (#1373)
- Fixed web wikilink rendering generating dead links for directory and stemless
  targets. In markdown pages, wikilinks pointing to a directory (`[[notes/]]`) or
  a stemless target (`[[notes/.md]]`, `[[.md]]`) were rewritten into invalid
  page links that yielded 404 responses in the web browser. They now remain as
  literal text, aligning web wikilink preprocessing with the wiki engine's link
  extractor. (#1364)
- `install-mcp` now writes the absolute path of the `ai-memory` binary as the
  `command` of every stdio bridge entry (Claude Code's session-aware entry,
  Muse Code and the session-less bridge of the other clients), as hook
  commands already did. A client started without `~/.local/bin` on its `PATH`
  no longer fails to spawn the bridge. The Docker wrapper keeps the bare
  `ai-memory`, and existing entries with either form are still recognized.
  (#1362)

- Fixed the session-start brief hiding a page's body behind a longer
  frontmatter excerpt. When a pinned, `_rules/` or `_slots/` page had a
  `summary:` or `abstract:` longer than its body, the brief printed that
  excerpt instead of the body, however much of `[briefing] max_chars` was
  left, so a small wiki whose pages fit did not get every body whole. Such a
  body now shows whole: it is priced at its own size when the brief decides
  which pages fit, and the bytes it saves over the excerpt go to other pages.
  A page with an empty body keeps its excerpt. (#1360)
- Fixed `ai-memory setup` wiring OpenCode 2 with OpenCode 1 artifacts. A
  named `--agent opencode` (or `open-code`), or an OpenCode found by the
  session store both majors share, always got the V1 function plugin
  `plugins/ai-memory.ts` and a direct `mcp.ai-memory` entry, which OpenCode
  2 does not load. `setup` now runs `opencode --version` once, as
  `install-mcp` and `install-hooks` already did for the generic spelling, and
  wires the V2 `{ id, setup }` plugin and nested `mcp.servers` entry when it
  reports major 2. A failed probe writes no OpenCode wiring and is reported
  as a setup problem; `--agent opencode2` still forces V2 without probing.
  (#1356)
- Fixed `ai-memory mcp-bridge` exiting when a client sent `server/discover`
  before `initialize`. A client that supports both the 2026-07-28 MCP revision
  and the older `initialize` handshake, such as Antigravity CLI 1.4 and the
  Antigravity 2.24 app, sends that probe first and falls back to `initialize`
  when the server answers with an error. The bridge ended the session instead,
  so the fallback found a closed pipe (`calling initialize: client is closing:
  EOF`) and the client never connected. Until `initialize` arrives, the bridge
  now answers every other request with a JSON-RPC Method not found error,
  ignores notifications such as the client cancelling its probe, and still
  answers `ping`. A client that starts with `initialize` sees no change.
  (#1355)

## [3.1.0] - 2026-10-16

### Added
- Added first-party IBM Bob support. `install-mcp --client ibm-bob --apply`
  (alias `bob`) merges a native Streamable HTTP server into
  `~/.bob/settings/mcp.json`, using Bob's documented `legacy` protocol
  negotiation so it skips the non-standard `server/discover` probe.
  `install-hooks --agent ibm-bob --apply` merges the five events common to
  Bob IDE and Bob Shell into `~/.bob/settings/settings.json`, preserves other
  settings and hooks, enforces capture exclusions over Claude-shaped tool
  payloads, and delivers the pending handoff as plain `SessionStart` context.
  Bob has no true `SessionEnd`, so finished sessions use
  `finalize-session --agent ibm-bob`. Managed transcript resume is not claimed
  without a documented stable native transcript store. (#1331)
- Added host-local native history continuation for managed harness switches.
  When `ai-memory run` moves a workstream from one harness to another, it pins
  the previous native session, validates it against the exact checkout, and
  exposes a private temporary visible-history dossier to the receiving child
  through `AI_MEMORY_PREVIOUS_SESSION_HISTORY`. The startup packet tells the
  agent to consult it for details omitted by the bounded portable ledger. The
  remote server receives no local path or transcript body; same-harness runs
  create nothing, foreign/missing stores fail closed to the portable fallback,
  and the dossier is deleted when the child exits. (#1327)
- Added opt-in `[consolidation] verbatim_residue = true`, which recovers a
  bounded set of literal error lines, paths, URLs, status codes and versions
  from observations omitted or truncated by the consolidation projection.
  The residue is marked as untrusted, grouped and indented so captured text
  cannot forge prompt structure, and never changes stored page content except
  through the existing structured LLM response. The default remains off and
  preserves existing prompt bytes. The eval harness can compare both states
  with `ab --residue` and `projection --residue`. (#1215)
- Grouped interactive `status` and `doctor` reports into sections with semantic
  colors, consistent margins and terminal-width wrapping, retaining every
  diagnostic field and remedy. Redirected, `NO_COLOR`,
  `TERM=dumb` and JSON reports kept their existing stdout format. (#1313)
- Added an opt-in server-rendered management console for users, sessions, and
  personal MCP API keys, using existing authentication and SQLite storage.
  Required the `management-ui` build feature and runtime switch. (#1231)
- Added opt-in session inspection and owned-session purging for signed-in
  browser users, enabled at runtime with `serve --enable-session-management`
  (`AI_MEMORY_ENABLE_SESSION_MANAGEMENT`). A user can purge only a session they
  own in a project they may write; an Admin can purge any. Requested in #1231.
  (#1267)
- Added opt-in self-service `aim_` API keys for signed-in browser users,
  enabled at runtime with `serve --enable-self-service-keys`
  (`AI_MEMORY_ENABLE_SELF_SERVICE_KEYS`). Labels must be 1 to 128 characters
  and a user may hold at most 20 active keys. A self-issued key survives a
  password reset or account disable and must be revoked separately. Requested
  in #1231. (#1268)
- Added `ai-memory search --global`, which searches the wiki pages of every
  project from the terminal instead of only the current one. Each hit shows
  its `workspace/project` in the text output and carries `workspace` and
  `project` fields in `--json`. The flag cannot be combined with
  `--workspace` or `--project`, and a search without it still resolves its
  scope from the current directory. The server side is `GET /admin/search`
  with no `workspace`/`project`: its hits now include `workspace` and
  `project` next to the fields they already had, and the route stays
  root-only on a multi-user server. Global search covers wiki pages only;
  raw observations and a search limited to one workspace are not part of
  this change. (#1253)
- Added kind and tier filters to the web search. The search page in `/web`
  has "Kind" and "Tier" selects, and `/web/search` accepts `kind` and `tier`
  for both a project search and a cross-project one. Every retrieval stream
  applies the filter in its own query, so other kinds cannot crowd out a rare
  one, a filtered search asks the streams for no more candidates than an
  unfiltered one, and the reranker scores only pages the filter keeps. Kind
  and tier both ignore case, a nonstandard kind is flagged on an empty
  result, and "Search all projects" keeps the filters. An unknown `tier` is
  a 400. (#1248)
- Added `ai-memory setup --plan`, which prints the plan and changes nothing,
  and `--plan --json`, which prints it as a JSON document with a `format`
  version for a script or front end to render. The plan now says what each
  detected agent was found by (its session store, its MCP config, or Muse's
  directory), numbers the agents, and lists the other agents `--agent`
  accepts. At the prompt you can type the numbers of the agents to wire
  instead of `y`; a number outside the plan changes nothing. (#1270)
- Added a native Windows path to the two-command install. `install.ps1`,
  published with each release next to its own `.sha256`, checks the release
  zip against that checksum, refuses archive entries that are absolute or
  hold `..`, unpacks it under `%LOCALAPPDATA%\Programs\ai-memory` and adds
  that directory to the user `PATH` (`AI_MEMORY_NO_MODIFY_PATH=1` skips it),
  with no administrator rights. `ai-memory setup` now has a service step on
  Windows: it writes an `ai-memory` value under the per-user `Run` key that
  starts a hidden `ai-memory service-host` at logon, and starts it right away.
  The value is written and read through the registry API, not by running
  `reg.exe`: an unsigned binary running `reg.exe add` on the `Run` key is a
  common persistence signal, and Bitdefender's behavioral engine quarantined
  `ai-memory.exe` for it (#1280). Its paths are written plainly, without the
  `\\?\` prefix a canonical path carries. Stopping the host does not run
  `taskkill` either: `setup` and `uninstall` leave a stop request in the data
  dir, and the host kills the server it started and exits. `taskkill` is
  only the fallback for a host that does not answer within ten seconds (one
  started by an older binary, or a hung one) or a server whose host already
  died.
  The host runs the server with no console window and restarts it after a
  failure, giving up after five failures within ten seconds of starting.
  `ai-memory uninstall --apply` stops the host and removes the value when it
  still has the shape `setup` writes and names this install's data dir, so an
  uninstall against another data dir (a second install, a test's temporary
  one) leaves the entry alone. `ai-memory doctor` and `ai-memory status`
  warn (`logon_binary_missing`, also in their `--json` output and when
  `status` cannot reach the server) when that entry names an
  `ai-memory.exe` that no longer exists, which is what an antivirus
  quarantine leaves behind, and say how to restore the binary or remove the
  entry. (#1271, #1280, #1300, #1311)
- Added `ai-memory setup --web`, which shows the setup plan as a page in
  your browser and applies the agents you tick there by running `ai-memory
  setup --yes --agent ...` and streaming its output to the page. The page is
  served on `127.0.0.1` behind a one-time address printed in the terminal
  (opened in the browser unless `--no-open` or there is no desktop), refuses
  requests with another `Host`, without the address's secret, or, for a
  change, without the page's own `Origin` and CSRF token, and holds no token.
  It stops on Finish, after 15 minutes without a request, or on Ctrl-C. (#1272)
- Added a desktop installer preview, `companions/ai-memory-desktop`: a Tauri
  app that uses an existing `ai-memory` install or copies its bundled one into
  the same per-user location as `install.sh` and `install.ps1`, then shows the
  `ai-memory setup --web` page in its own window. CI builds unsigned Linux,
  macOS and Windows installers on manual dispatch; they are not attached to
  releases until the project signs them. `setup --web` gained a hidden
  `--stop-on-stdin-eof` flag so the page stops when the app does. (#1273)
- A prompt that starts with `reload context` (for example `reload context
  after last compaction, then …`) now puts the stretch of the session that
  its last compaction dropped back in front of the agent: the prompts typed
  between the latest two compactions, verbatim; the last captured reply (with
  the assistant-capture opt-in); and the project's open handoffs, listed
  without claiming them. The new read-only `GET /recap` route builds it from
  captured observations. Claude Code and Codex receive it with that prompt
  through `UserPromptSubmit` `additionalContext`, OpenCode V1/V2 through the
  plugin's system/context hook, and Grok Build on the next `PostToolUse`.
  Serving the recap writes nothing, so a reload never consumes a baton (#1230).
- Added first-party CodeBuddy Code (Tencent) support. `codebuddy` is an
  `AgentKind` (migration V81), so hook events are attributed to it and a
  Claude Code-shaped tool payload (`tool_name`, `tool_input`, `tool_response`)
  is stored as a closed tool observation instead of an empty `other` capture.
  `install-hooks --agent codebuddy` (alias `code-buddy`) merges native
  `ai-memory hook --event … --agent codebuddy` commands for seven events
  (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`,
  `PreCompact`, `Stop`, `SessionEnd`) into the `hooks` key of
  `~/.codebuddy/settings.json`, keeps sibling settings and your own hooks,
  and changes nothing on a re-run. There is no script bundle. The
  `SessionStart` hook delivers the pending handoff through
  `hookSpecificOutput.additionalContext`, and a capture-only `SessionStart` or
  `UserPromptSubmit` prints nothing, since CodeBuddy appends that output to
  the session. A `SessionStart` without `cwd` falls back to
  `CODEBUDDY_PROJECT_DIR`. `setup` wires CodeBuddy when
  `~/.codebuddy` exists, `setup-agent --agent codebuddy` prints the hook
  block, and `uninstall` removes the entries. Transcript backfill and
  headless `codebuddy -p` session close are not part of this change.
  Requested in #1299. (#1312)
- Added the `memory_restore_page` MCP tool: without `rev` it lists the git
  checkpoints that changed a page, and with `rev` it writes that version back
  through the wiki write path (sanitizer, admission, slots and supersession
  apply), keeping the checkpoint's frontmatter. Restoring can bring back text
  a root deleted or purged, so both listing and restoring need the same admin
  authority as `/admin/restore-page`. The MCP surface is now 24 tools. (#1307)
- Added an opt-in sweep of old hook event ledgers by age. With `[decay]
  ledger_retention_months = N` (env `AI_MEMORY_DECAY__LEDGER_RETENTION_MONTHS`;
  `0`, the default, disables it; a negative value is rejected at startup), the
  forget sweep deletes a project's `log-YYYY-MM.md` once `N` whole UTC calendar
  months have passed after its month ended. A file qualifies only when its name
  is a rotated ledger **and** its content opens like a ledger, so a page that
  merely shares the name is never deleted; that content gate is repeated after
  the blocking admission round-trip. `log.md`, the current month and the
  previous month are never deleted whatever `N` is. The deletion goes through
  the wiki (`Wiki::delete_event_ledger`, under the mutation guard) and never
  writes the database; a dry run reports `ledgers_prunable` and
  `ledger_bytes_prunable` and deletes nothing, and a real run reports
  `ledgers_pruned`, `ledger_bytes_pruned` and `ledger_page_rows_left` (legacy
  page rows it left alone) in the `forget-sweep` / `memory_forget_sweep`
  report. Each removal consults the blocking admission chain on the new
  `delete_event_ledger` op, the same check a page delete runs: a `reject`-policy
  webhook keeps the file, which the sweep counts in `ledgers_undeleted`, keeps
  going and retries on the next run, and non-blocking observers are told only
  after the unlink. The deletion is permanent on disk; the wiki's git history
  keeps the blobs a checkpoint already captured. (#1322)

### Changed
- `ai-memory setup` now ends by naming the agents to restart and the question
  to ask one of them, "What do you remember about this project?", instead of
  a generic restart line. `install.sh` names the link's full path in its
  `next:` line when `~/.local/bin` is not on `PATH`, so the suggested command
  no longer fails with "command not found". The AUR install and upgrade
  messages, and the README Fedora, Arch and macOS app steps, point to
  `ai-memory setup` instead of the manual `init`, `systemctl` and
  `install-*` commands. (#1270)
- Changed how the opt-in session-start brief (`[briefing]
  inject_on_session_start`) spends `max_chars`. Every pinned, `_rules/` and
  `_slots/` page now gets a short excerpt first, taken from its frontmatter
  `abstract:` or `summary:`, or else from the prose it opens with (read on
  into its first list items). The budget left deepens pages to a longer
  excerpt and then the whole body: pinned and `_slots/` pages first, then
  pages a few bytes short of whole, then the cheapest bodies. Before, the
  brief printed whole bodies in order, so one long `_rules/` page was cut with
  a `[truncated by ...]` note and every page after it became an "omitted"
  path. Bodies are no longer cut: a body that does not fit whole shows its
  excerpt. Four or more unpinned excerpts from one folder share a heading,
  and the omitted list and the closing note point at `memory_read_page`.
  Small wikis whose pages fit still get every body whole. A project with many
  standing pages now sees all of them, fewer in full: pin a page, or give it
  an `abstract:`, to control what it shows. The change adds no marker key
  and no migration. (#1264)

### Fixed
- Restored fresh source installs after crates.io yanked every `zip` release
  compatible with Candle 0.11. Cargo now patches `zip` 8.6.0 to its immutable
  upstream release commit, and `cargo-deny` permits only that repository with
  an exact revision. Locked builds keep the same reviewed code, while
  `cargo install --path crates/ai-memory-cli` can resolve from a clean graph
  again. The patch can be removed when Candle publishes support for `zip` 9.
- Fixed the forget sweep's raw-observation prune deleting the raw capture of
  a session that still has a queued consolidation. A session resumed after its
  first summary gets a new `session_consolidation_jobs` row (`pending` or
  `running`) while its old summary page is still live, so the prune could
  delete the session's raw observations before the queued job read them, and
  the job would consolidate a truncated session. The prune and its dry-run
  count now share one exclusion: a session with a `pending` or `running`
  consolidation job, or resumed capture newer than its last SessionEnd
  generation, keeps every observation, however old; `completed`, `failed` and
  `superseded` jobs do not block after the session is fully ended. (#1324)
- Fixed SessionEnd loading every observation of the session into memory, up to
  three times, on the hook path. One production claude-code session held
  948,136 observations, so ending it deserialized close to a million rows
  (bodies included) per read. The lifecycle-only decision is now one `EXISTS`
  query, and the summary page and the auto-handoff are rendered from bounded
  reads taken in one read transaction: SQL aggregates for the counts and the
  "last of a kind" markers, the 250 first and 250 last rows the raw list
  prints, and early-exit scans for the first or last prompt that passes the
  usual filters; subagent-preamble prompt bodies are read one at a time and
  only until one names the page. The page, the handoff and the lifecycle-only
  decision are unchanged byte for byte (an equivalence test holds them to the
  original row-list code on sessions of every shape). What still grows with
  the session is what the page itself lists: the title of every user prompt.
  The PreCompact and PostCompaction checkpoint page uses the same bounded
  reads. The writer's lifecycle-only re-check and the reader now build their
  query from one shared predicate. (#1323)
- Fixed `ai-memory run --yolo` failing with `401 Unauthorized` after it
  re-ran itself under ai-jail on an install whose bearer token lives in
  `[auth].bearer_token_file`. ai-jail's private home hides the data dir, so
  the jailed run had no token. The outer run now passes the token it resolved,
  and a `server_url` set in `config.toml` or derived from `bind`, into the
  jail through the environment, never the command line. (#1284)
- Fixed every structured LLM call (consolidation, lint, auto-improve and the
  rest) failing with a 400 on Claude Opus 5.5, Sonnet 5.5, Fable 5.1 and
  Mythos 5.1. Those models reject a forced `tool_choice`, which the Anthropic
  provider sent to make the model call its `result` tool. They now get the
  default `auto`, with a tool description that asks for the call, and a reply
  that carries the JSON as text is read as the result. Other Claude models keep
  the forced call. (#1328)
- Fixed `AI_MEMORY_LLM_REASONING_EFFORT=none` failing every Anthropic request
  to Claude Opus 5.5 and Sonnet 5.5 with a 400. Both reject
  `thinking: {"type": "disabled"}`. Opus 5.5 now gets no `thinking` field, as
  Fable and Mythos already did, and Sonnet 5.5 gets
  `thinking: {"type": "between_tools"}`, its way to turn thinking off. (#1326)
- Fixed the Anthropic provider rejecting any response that carried a
  `thinking` or `redacted_thinking` block as an unknown variant. Claude
  Opus 5, Sonnet 5, Haiku 5.5 and the later Opus, Sonnet, Fable and Mythos
  models think when a request leaves `thinking` out, and Claude models from
  4.6 on are sent adaptive thinking once `AI_MEMORY_LLM_REASONING_EFFORT` is
  set, so `memory_explore` and `ai-memory llm-test` failed as soon as the
  model thought. The provider now skips the blocks it does not read. (#1325)

## [3.0.1] - 2026-10-15

### Fixed
- Fixed the WinSW v2.12.0 service-account example using the v3
  `<username>` element. WinSW v2.12.0 expects separate `<domain>` and `<user>`
  elements; it ignored `<username>` and installed the service as
  `LocalSystem`, which cannot safely own a wiki under another user's profile.
  The Windows guide now uses the version-correct XML, grants service logon,
  explains reinstalling an existing service, and verifies its recorded
  `StartName`. (#1321)
- Fixed `/web/health` warning that hook events wait in the local spool during
  every active session. Hooks spool each event first and deliver it at the turn,
  compaction or session boundary, so a few fresh events in the spool are normal,
  and `ai-memory doctor` already reports them as information. The page now warns
  only when an event has failed a delivery attempt, when the oldest event has
  waited 15 minutes or more, or when its age is unknown; a full spool is still
  an error. (#1320)
- Fixed a hook claiming a handoff from the wrong project when an event named
  no directory. A `SessionStart` (or Kimi Code's `UserPromptSubmit`, or Grok's
  first `PostToolUse`) whose payload carried no `cwd` sent `GET /handoff` with
  no scope, so the server resolved its default project or the caller's last
  active one, and the hook consumed that project's handoff. The native hook,
  the shell and PowerShell hook bundles, and the generated OpenCode, OpenCode 2,
  OMP and Pi integrations now fetch no handoff without a directory, for every
  agent; the native hook says so on stderr at session start. The handoff stays
  open for `memory_handoff_accept`. Devin still falls back to
  `DEVIN_PROJECT_DIR`, then the hook's own directory. (#1312)
- Fixed `ai-memory setup` reporting "ai-memory is set up" after it installed
  Codex hooks that Codex had not trusted yet. Codex skips an untrusted hook,
  so Codex sessions went uncaptured. When Codex was wired, `setup` now asks
  Codex for the hooks' trust state, the way `doctor` does, and when any are
  untrusted or modified it names them and says to open Codex, run `/hooks`,
  and trust them. It still exits 0. (#1313)
- Fixed `install-instructions` treating a line that is exactly `@AGENTS.md` as
  proof that Claude Code loads the `AGENTS.md` being written. Claude Code
  resolves `@path` from the file that contains the import, including in the
  middle of a sentence, expands `~/` from the home directory, and ignores
  imports inside code spans and fenced blocks. `@AGENTS.md` in
  `.claude/CLAUDE.md` loads `.claude/AGENTS.md`, a fenced `@AGENTS.md` loads
  nothing, and `@AGENTS.md` in a parent directory loads that directory's file.
  The note now compares the resolved path with the file being written and
  names the import that reaches it. Recursive detection reads at most 256 KiB
  per file and 1 MiB per import graph, and skips oversized or non-UTF-8 files.
  (#1298)
- Fixed Antigravity CLI posting a session start and claiming a handoff on every
  user turn: `invocationNum` restarts at 0 each turn, so only the first turn of
  a conversation (keyed by `conversationId`) now maps to SessionStart, in the
  native, shell and PowerShell hooks. Payloads without a `conversationId` keep
  the previous per-turn behavior. A conversation resumed in a new process does
  not start a new session, so a handoff left meanwhile is read with
  `memory_handoff_list` rather than injected. (#1306)
- Fixed `llm-test --provider anthropic-oauth` reporting Anthropic's refusal of a
  `claude setup-token` token as a plain rate limit: that 429 now carries a hint
  that it is not a real rate limit and names the alternatives, which
  `docs/llm-providers.md` already describes. (#1170)
- Fixed the curator report treating a per-user focus slot
  (`_slots/<operator>/current-focus.md`) as an ordinary slot. It only
  recognised the shared `_slots/current-focus.md`, so with per-user slots the
  focus slot got the 30-day stale threshold instead of the 7-day one and was
  reported three weeks late. (#1314)
- Fixed multi-page consolidation losing every page of a batch when the
  model gave one page a path that cannot be repaired: a leading slash, a
  `..` or `.` segment, or an empty segment. Path validation failed the whole
  session's consolidation, so the valid pages in the same answer were never
  written. That page is now skipped with a warning and the others are
  written, as already happened for paths that fail the portability check.
  (#1315)
- Fixed auto-improve patches losing track of a page's sections after a code
  block that contains a different fence. A line of three backticks inside a
  `~~~` block (or a shorter run inside a longer fence) ended the block early,
  so the headings after it were missed, and a `replace_section` on the
  section before them replaced those sections too. Profile harvesting had the
  same flaw: the code after such a line was read as prose and could be
  harvested as a preference. A fence now closes only on a run of the same
  character that is at least as long, with no more than the three leading
  ASCII spaces CommonMark permits. Four-space, tab and Unicode-whitespace
  pseudo-fences stay code in profile harvesting, section patches and wiki
  link extraction or rewriting. (#1316)
- Fixed the thin-client commands ignoring a custom `bind`, which could write
  into the wrong store. `server_url` defaulted to `http://127.0.0.1:49374`
  and was never derived from `bind`, so `ai-memory --data-dir X status` (and
  `write-page`, `search`, `purge-project`, ...) called the default port
  whatever `bind` said. With nothing listening there the command failed; with
  another server listening there it operated on that server's data, and one
  reporter wrote test pages into their real store this way. When neither
  `config.toml` nor `AI_MEMORY_SERVER_URL` sets `server_url`, it is now
  derived from `bind`: an unspecified address maps to loopback (`0.0.0.0` to
  `127.0.0.1`, `[::]` to `[::1]`) and any other host is used as given,
  hostname included. An explicit value in the file or the environment still
  wins, even when it names the default URL; a `bind` that is not a
  `host:port`, or one on port 0, leaves the default URL alone; and the default
  `bind` resolves to the same URL as before, so an install that never changed
  either key is unaffected. `install-hooks` and `install-mcp` still prefer an
  existing MCP entry's URL, and otherwise write the derived URL instead of the
  default port. The loader now retains that explicit provenance when the file
  deliberately names the default URL. (#1269)
- Fixed a burst of sessions in a directory with no backfill marker launching
  one `backfill --auto` per session. The SessionStart hook now takes an
  atomic in-progress marker before it spawns the backfill, so concurrent
  sessions in that directory start one; the marker is dropped when the worker
  ends and a leftover one stops blocking after 30 minutes. The backfill's
  emptiness check against the server also gives up after 30 seconds instead
  of waiting forever on a saturated server. Keying the trigger on the project
  rather than the directory is not part of this change. Each marker now has an
  unpredictable ownership nonce under an advisory lock, so a delayed worker
  cannot refresh or remove a newer stale takeover. (#1287)
- Fixed `/web/pending` offering Approve and Reject buttons that always failed
  with `401: unknown error` on a server with a bearer token and no password
  sign-in. The browser reaches `/web` there with the root token over HTTP
  Basic, which only admits reads. The page now says so, points to password
  sign-in, and shows each proposal's `ai-memory pending-writes approve` /
  `reject` command instead, separately quoted for POSIX shells and PowerShell;
  stored workspace or project names cannot inject shell syntax. A decision
  that fails for another reason now shows the server's message even when it is
  plain text. (#1288)
- Fixed the managed routing snippet's claim that Claude Code never reads
  `AGENTS.md`. Claude Code 2.1.277 and later reads it when no `CLAUDE.md`,
  `.claude/CLAUDE.md`, or `CLAUDE.local.md` is present, and reads that file
  instead when one exists. The `@AGENTS.md` import is how a canonical
  `AGENTS.md` reaches sessions that read only `CLAUDE.md`. (#1276)
- Fixed bundled hook discovery for a binary installed in a standard Unix
  prefix such as Nix: `install-hooks` and `setup-agent` now probe
  `<prefix>/share/ai-memory/hooks/` from `<prefix>/bin/ai-memory`, and
  `setup-agent` checks it before the fixed `/usr/local/share` and
  `/usr/share` locations. (#1275)
- Fixed `ai-memory install-hooks` and `setup-agent` failing on a second run
  when the staged hook scripts were read-only copies from a read-only package
  store (the Nix store ships them `0444`). Staging now replaces a read-only
  copy instead of erroring. (#1275)
- Fixed generated hook commands baking an absolute `/nix/store/...` binary
  path that Nix garbage collection later deletes. A binary running from the
  Nix store now renders the bare `ai-memory` command, resolved through `PATH`
  when the hook runs. (#1275)
- Fixed the NixOS service lacking `git` on `PATH`: the module now adds
  `pkgs.git` to the unit's `path`. The package binary stays unwrapped so the
  live-process guard can still see a running server. (#1275)
- Fixed Windows capture dropping the body of file and shell tool events
  the client had kept. With `[capture] ignore_paths` active, server
  re-inspection compiled a POSIX never-match sentinel and treated the
  policy as invalid, so a kept Read or Bash became metadata-only. The
  sentinel now follows the event cwd's path flavor. (#1250)
- Fixed `GET /admin/sessions/by-agent`, and so `ai-memory doctor` and
  `ai-memory backfill`, taking minutes on a large project (178 s for 780
  sessions over 185k observations). Without planner statistics SQLite
  answered each session's capture probe from the project-wide index and
  rescanned the whole project once per session; the probe now always uses the
  session index (0.3 s on the same store). The session list and session
  detail reads behind `/web`, `/api/v1` and `memory_read_session_observations`
  ran the same per-session probes and are pinned the same way. (#1257)
- Fixed pages written by an auto-improvement approval, a batch write or a
  checkpoint restore getting no embedding. An approval (through
  `pending-writes approve`, the `memory_auto_improve` tool,
  `POST /admin/auto-improve` or the scheduler), the batch writes behind
  consolidation, the forget sweep, dream and bootstrap, and
  `ai-memory restore-page` wrote and indexed the page but never embedded
  it, so it stayed out of the vector stream of hybrid search until an
  embedding backfill ran, which by default is only at the next server
  start. These paths now embed each written page the same way
  `memory_write_page` does. A provider or embedding-store failure after the
  durable page commit is recorded for backfill but no longer reports the whole
  mutation as failed or prevents later post-commit webhook dispatch. (#1258)
- Fixed `ai-memory run` reporting `server unavailable` for a heartbeat the
  server answered and rejected. A heartbeat is rejected once its managed run
  stops being active, which on a workstation usually means a later `run`
  prepared a workstream and expired every active run whose lease had already
  passed. The launcher printed the outage notice for a failure of any kind and
  sent the real reason to a `debug` line nobody sees at the default level, so a
  server that answered `409 managed run lease is not active` in about a
  millisecond read as an outage. The notice now carries the server's own reason
  for a rejection, and keeps the outage wording only for a server the launcher
  could not reach. A peer that accepts the connection but closes before an HTTP
  response is also classified as unreachable, and the tests no longer race to
  reuse a released ephemeral port. (#1277)
- Fixed `ai-memory run --jail` losing the configured server route inside
  ai-jail's private home. The outer run forwards an explicit or bind-derived
  `server_url` and `base_path`. It does not promote a root bearer read from
  `config.toml` or `bearer_token_file` into the harness environment: that case
  now stops with an actionable error and requires a least-privilege
  `AI_MEMORY_AUTH_TOKEN`, while a token the operator already supplied in the
  environment continues across the existing child-process boundary. (#1284)
- Updated rustls to 0.23.46 for RUSTSEC-2026-0346, -0347, -0348 and -0349,
  in the server and in the importer, relay and wikisync companions, and the
  importer's anyhow to 1.0.104 for RUSTSEC-2026-0190. (#1286)
- Fixed the hook spool delivering nothing after `ai-memory auth enable`
  while it still held entries captured before the switch. Those entries
  carry no credential and sort first, so their batch was refused with `401`
  and the drain stopped there, never posting the entries behind them that
  carry the accepted token. A refused credential now only holds back the
  entries that carry it: they stay queued, the first of them charged once
  per pass, and the drain carries on with the rest. Entries captured with no
  credential are still dropped once their attempt budget runs out; they are
  never resent with the current token, which would attribute them to the
  operator. (#1283)
- Fixed `install-instructions` writing the block into `AGENTS.md` alone, with
  no warning, when Claude Code would never read it. Claude Code reads
  `AGENTS.md` only when no `CLAUDE.md`, `.claude/CLAUDE.md` or
  `CLAUDE.local.md` exists in the directory or above it, so a developer's
  `CLAUDE.local.md` hid the block. The command now names the file Claude Code
  reads instead and how to import `@AGENTS.md` from it. (#1297)
- Fixed `move-session` leaving prompt profile candidates and ingest keys in the
  source project. When a session is moved or re-homed into another project, its
  prompt `profile_candidates` (`source_ref = 'session:<id>'`) and `ingest_keys`
  were not re-stamped into the target project, which distorted cross-project
  profile convergence and caused a subsequent `purge-project` of the source
  project to destroy them via cascade. They now re-stamp in the same transaction. (#1265)
- Fixed the SQLite `-wal` file staying as large as the database after a
  `VACUUM`. `compact`, `reclaim-ledger-versions --compact` and the session,
  project and workspace purges with compaction now run `PRAGMA
  wal_checkpoint(TRUNCATE)` after the rewrite, and the store's writer
  connection sets `journal_size_limit` to 64 MiB. A checkpoint that a reader
  holds back is logged at `warn` and the operation still succeeds. A 29.5 GiB
  database that shrank to 6.3 GiB kept a 17.8 GB WAL, and the next restart
  spent 9 minutes replaying it. `serve` now also drops its read connections
  and checkpoints the WAL on SIGINT, SIGTERM, Ctrl-C or the end of stdio
  input, waiting at most 5 seconds; a read that arrives after that point is
  refused. A hard kill before the checkpoint still leaves the WAL to replay.
  (#1317)
- Fixed the hook event ledgers (`log.md`, `log-YYYY-MM.md`) being committed to
  the wiki's git repository. Every checkpoint after a hook append wrote a new
  whole-file blob of the ledger, and nothing packed them: one install's
  `wiki/.git` reached 3.49 GB, 229 MB per version of a single ledger.
  Checkpoints now leave ledgers out, recognized by name and by content, so an
  ordinary page named like a ledger stays versioned. A ledger an earlier
  version committed is dropped from the git index, never from disk, by the next
  checkpoint. Existing history keeps its old blobs; `docs/lifecycle-ops.md`
  explains how an operator can rewrite it. (#1318)
- Fixed source-built Docker images failing after the plugin renderer began
  embedding the project license. The builder now copies `LICENSE` before
  compiling, and the packaging test guards that compile-time input.

## [3.0.0] - 2026-10-13

### Added
- Added backlinks, outgoing links and an outline to the web page view. A page
  in `/web` now has a side column (below the text on narrow screens) with "On
  this page", the h2 and h3 headings linked to their anchors (shown from two
  headings up); "Cited by", the pages that link to it, with an empty state;
  and "Cites", the pages it links to. Each group lists ten pages and then "and
  N more", and a page in another project carries its `workspace/project`. A
  link from a project the viewer cannot read is left out, as in the
  `/api/v1` page response. (#1246)
- Added ai-memory as a marketplace plugin for Claude Code and Codex. The
  repository is now a plugin marketplace: `claude plugin marketplace add
  akitaonrails/ai-memory` then `claude plugin install ai-memory@ai-memory`,
  or `codex plugin marketplace add akitaonrails/ai-memory` then `codex plugin
  add ai-memory@ai-memory` (Codex runs the hooks only after you trust them in
  `/hooks`; trust survives plugin upgrades). Each plugin carries the
  lifecycle hooks, the MCP tools through `ai-memory mcp-bridge`, the routing
  skills and a `status` skill that runs `ai-memory doctor`. The hooks call
  one short POSIX launcher that hands every event to the installed binary's
  native `ai-memory hook`, so `ignore_paths`, allowlist mode, marker scope
  and server profiles apply exactly as for `install-hooks`; without the
  binary the plugin captures nothing, says so once at session start and
  never blocks the agent. The binary is still installed separately. Catalogs
  pin each plugin to the release tag, and `plugins/` is generated by the
  hidden `ai-memory render-plugins`, with a test that fails when the
  committed files drift from it. When Claude settings-file hooks and the
  plugin are both installed, the settings hooks win and the plugin skips the
  events they deliver, but only a settings hook with a catch-all matcher
  (empty, `*` or absent) counts; sessions with no project folder are not
  captured through the plugin. Droid running the Claude Code plugin gets the
  same treatment: the plugin skips folderless sessions and the events
  `install-hooks --agent droid` already delivers. The Claude Code hooks start
  the launcher with `sh`, a relative `ai_memory_bin` option is ignored, and
  the plugin trees and every `*.sh` are pinned to LF line endings. With no
  server URL set, the launcher omits `--server-url`; a binary older than 3.0
  rejects that, so the launcher retries it once against
  `http://127.0.0.1:49374` and prints an upgrade hint. The plugins need
  ai-memory 3.0 or later. On Windows, Codex calls `ai-memory hook` directly
  without the launcher, so folderless sessions are captured there and a
  missing binary goes unreported; `docs/install.md` records this. `setup` and `ai-memory run` no longer write settings
  hooks, MCP entries or skills for an agent whose plugin is enabled;
  `doctor` reports each plugin, version skew, double wiring and Codex plugin
  hooks Codex skips; `upgrade` also updates the Claude Code plugin;
  `uninstall` removes the plugins. `ai-memory hook --server-url` and
  `ai-memory mcp-bridge --server-url` now treat an empty value as unset and
  use the configured server, and `hook --server-url` may be omitted. Each
  release attaches `ai-memory-claude-plugin.zip` for the Claude desktop app's
  plugin upload. See `docs/install.md#marketplace-plugins`. (#1166)
- Added a recall trace to web search. A project page has its own search box,
  and a search with `workspace` and `project`
  (`/web/search?q=…&workspace=…&project=…`) now ranks with the same hybrid
  ranker as `memory_query` for that project: FTS5, entity, vector, graph and
  observation streams, the authority adjustment, and the reranker when one is
  configured. The server now hands its configured embedder and reranker to the
  web UI, and the reranker's four-call concurrency limit is shared with
  `memory_query`. With "Explain ranking" (`explain=1`) each hit shows its rank,
  raw score and RRF contribution in every stream, the fused score, the
  authority multiplier, and the intent boost and rerank score when present;
  the page also lists the streams that ran, the embedder and reranker in use,
  and each stream's time in milliseconds. A web search without a scope is
  still the cross-project FTS5 search, as `memory_query(global=true)` is.
  Project search follows the per-project read rule: a viewer without a
  grant on a restricted project gets a 403 and no trace, and an unknown project
  is a 404.
- Added a root-only server health page at `/web/health`, linked from the web UI
  header. It shows the hook counters since the server started (accepted, shed
  with 429 by saturation or rate limit, stored, failed, dropped), the writer
  queue depth, the hook spool and recovery journal in the server's data
  directory, the consolidation queue (last completion, pending, running,
  completed and failed jobs), the configured embedder, both providers' status
  and the stored vector identities. Failing checks are listed with the command
  that fixes them, the same lines `ai-memory status` prints: `ai-memory
  recover` for a backed-up spool or journal, `ai-memory compact --confirm` for
  reclaimable space, `ai-memory embed` for pages without vectors, `ai-memory
  embed --force` for vectors made under another model, and the LLM provider's
  retry command. The page is read-only and is gated like `/web/pending`: on a
  multi-user server anonymous requests get a 401 and database users a 403. It
  never shows provider error text, page content or project names.
- Added a two-command native install for Linux and macOS:
  `curl -fsSL https://github.com/akitaonrails/ai-memory/releases/latest/download/install.sh | sh`,
  then `ai-memory setup`. `install.sh` is a new release asset with its own
  `install.sh.sha256`. It downloads the release tarball for the machine, checks
  it against the published `.sha256` file and refuses to install when that file
  is missing, names another asset or does not match, or when the archive holds
  an absolute or `..` path or a symlink or hard-link member. Its `wget`
  fallback for the default GitHub URL runs only with `--https-only` and
  refuses a `wget` that lacks the flag. It unpacks under
  `~/.local/lib/ai-memory` without restoring file ownership, links
  `~/.local/bin/ai-memory`, needs no root, leaves an existing non-link
  `ai-memory` (such as the Docker wrapper) alone, and runs nothing when the
  download is cut short. The new `ai-memory setup [--yes] [--agent <name>]...
  [--no-service]` runs `init` (a fresh data dir gets the root bearer token),
  installs and starts a per-user service rendered from the packaged systemd
  user unit or launchd LaunchAgent with this install's binary, data dir and
  config, wires MCP, hooks and global Agent Skills for each named or detected
  agent, and ends with a read-only check of `/healthz`, `memory_status` and
  `doctor`. The unit names a stable path to the binary (the invoked path, an
  `ai-memory` on `PATH`, or Homebrew's `opt/bin` link) when the resolved
  binary sits in a versioned Homebrew Cellar or `/nix/store` path, so the
  service survives an upgrade or garbage collection. It shows the plan and
  asks first; without a terminal it changes nothing unless given `--yes`. A
  second run changes nothing. Windows has no service step. `ai-memory
  uninstall --apply` stops and removes that service, but only a unit `setup`
  wrote and nobody edited since; any other unit at that path is left alone
  and reported. With `--purge-data`, uninstall refuses a live ai-memory
  process before it stops the service. `INSTALL_FOR_AGENTS.md` tells an AI agent how to install
  ai-memory for its user, and `scripts/onboarding-acceptance.sh` measures the
  path from a clean home to the first returned memory.
- Added page history and session replay to the read-only web UI. Each page
  links to its history (`/web/w/<ws>/<proj>/h/<path>`): every stored version,
  newest first, superseded ones included, so a version a concurrent write
  replaced stays visible, with timestamps and the author of attributed writes,
  plus a server-side unified diff between any two versions (by default the
  latest against the version it replaced). Expired versions are hidden, and a
  page whose TTL has passed shows no history. The same data is available as JSON
  at `GET /api/v1/workspaces/{ws}/projects/{proj}/history/{*path}`. The version
  list is capped at 200 per request, and the diff refuses inputs over 512 KiB,
  10,000 lines or 1,000 changed lines and stops at 2,000 output lines. The
  project page lists recent sessions, and each opens a timeline
  (`/web/w/<ws>/<proj>/s/<session-id>`) that pages through its observations in
  capture order with first/prev/next/last links and a jump field; with
  JavaScript, a slider and `j`/`k` keys step one observation at a time. It uses
  the same readers, owner filter and caps as the `/api/v1` session routes, and
  observations render as escaped text. Both views follow the per-project read
  rule: a non-grantee of a restricted project gets a 403, and a version id or
  session id from another project or workspace reads as not found. The
  `ai-memory-web` crate now has a `clippy.toml` that forbids the `Wiki` write
  and destructive methods, so a write path in the web UI or `/api/v1` fails
  `cargo clippy -D warnings`.
- Added an observation stream to `memory_query` ranking, on by default
  because it raised hit@5 on the retrieval eval for both zero-LLM and
  local-embedding search while staying inside its latency and context-token
  budgets. To keep the previous ranking, set `[retrieval]
  observation_stream = false` (or
  `AI_MEMORY_RETRIEVAL__OBSERVATION_STREAM=false`); ranking is then identical
  to before. A zero-LLM
  session page keeps only a short excerpt of each turn, so the detail a
  question asks about often lives only in the session's observations. With the
  flag on, project and `scopes` searches also run full-text search over
  observations in the same project, and each matching session votes once,
  through its best-matching observation, for its own latest
  `sessions/<id>.md` page as one more RRF stream. A page the stream voted for
  takes its lexical evidence from the stream alone: page FTS over its
  title-only body still reports a rank but adds nothing, so a session that
  only shares topic words in its titles cannot outvote the session holding
  the answer. When page search did not
  match the page itself, the matching excerpt becomes the hit's snippet, and
  `explain=true` lists `observation` in `streams_active` whenever the stream
  runs and reports the matched observation ids. The excerpt and the ids are
  shown only when the caller may read that session's timeline; another
  operator's observations still vote for the shared session page. The stream
  finds the project's observation range with an index seek. Hits are still
  pages and nothing is written; sessions without a page
  keep the `raw_hits` fallback, and `global=true` search is unchanged.
- Added a root-only `GET /admin/metrics` endpoint in Prometheus text format.
  It exposes the hook admission and delivery counters, MCP tool calls split
  into reads and writes, and fixed-bucket latency histograms for `POST /hook`
  and `memory_query`. Every label comes from a fixed set: no query text, page
  body, prompt, client or project name, scope or token appears in the output.
  On a multi-user server only root can read it, like every `/admin/*` route.
- Added a `timings` object to `memory_query` responses with `explain=true`:
  each retrieval stream's wall time in milliseconds (`fts_ms`, `entity_ms`,
  `vector_ms`, `graph_ms`, `observation_ms`, `rerank_ms`), summed over `scopes`.
  Streams that did not run are left out, and a query without `explain` reads
  no clock for them.
- Added a Grok Build CLI first-turn handoff rule. `install-hooks --agent grok
  --apply` and `install-skills --scope global --agent grok` write
  `$GROK_HOME/rules/ai-memory-handoff.md` (into the Grok home the hook file
  was written to), which has the model call `memory_handoff_list` as its first
  tool, through `use_tool` with the qualified key
  `ai-memory__memory_handoff_list`, before reading any file. Grok discards
  SessionStart stdout, so that call is what lets the first PostToolUse claim
  the baton through GET `/handoff`. The rule corrects `workspace` and
  `project` from the marker or git remote when the first list is empty or
  answers with a scope error, and treats the handoff PostToolUse claimed as
  authoritative. A same-name file without the managed marker is kept unless
  `--force`; `uninstall --only hooks` or `--only skills` removes the managed
  rule. (#1228)
- Added the end reason to session-end observations. When a harness's
  `SessionEnd` payload carries a `reason` (Claude Code sends `clear`,
  `logout`, `prompt_input_exit` or `other`), its first line is stored,
  sanitized, as the observation body, so consolidation can tell a normal
  quit from anything else, and the zero-LLM session page closes its summary
  with `ended (<reason>)`. Payloads without a reason are stored as before.
  (#1225)
- Added pending cross-project mail to the web UI. Project cards carry an amber
  `N inbox` badge when messages are waiting for an agent in that project, the
  home page summarises the total and links the projects holding mail, and the
  project page gains a read-only Mailbox section listing up to five of them
  (subject, sender, a snippet, age; "5 of N" when more are waiting), with an
  empty state when there are none. A sender the viewer may not read is shown as
  "a project you cannot read", and the page never pops or cancels a message.
  (#1202)
- Added `install-mcp --client prime-agent`, which registers ai-memory with
  Prime Agent (PrimeIntellect-ai/prime-agent), merging an HTTP entry into the `mcpServers`
  map of `$PRIME_AGENT_CODING_AGENT_DIR/settings.json` (default
  `~/.prime/agent/settings.json`) and preserving other settings and servers.
  With a token the entry names `"bearerTokenEnvVar": "AI_MEMORY_AUTH_TOKEN"`
  and the token is not written; Prime Agent 0.10 counts a user HTTP server as
  connected, and lists it to the model, only with that variable set (or an
  OAuth grant), so export it where you launch `prime-agent`. Without a token
  the server is still callable through `mcp.call_tool("ai-memory", ...)` but is
  not listed. MCP-only: Prime Agent 0.10 has no lifecycle hooks. (#1163)
- Added `expected_page_id` (write only if that is still the page's latest
  version) and `create_only` (write only if the page does not exist) to
  `memory_write_page`, and `expected_page_id` to `memory_delete_page`. A precondition
  that no longer holds fails with `reason: "precondition_failed"` and the
  current version, and changes nothing. `memory_read_page` returns the version
  as `page_id` and `/api/v1` pages as `id`. This is the compare-and-write the
  team-wiki sync needed (#986).
- The `ai-memory-wikisync` companion gained CI and post-merge integration
  (#986, slice 5): `sync --check` writes nothing and exits 0 in sync, 3 on
  drift and 4 on conflicts or refusals (a clone without sync state compares
  the repository with the server directly), and `install-hook` /
  `uninstall-hook` manage a marked git `post-merge` block that runs `sync`
  after each merge: a dry-run report unless `--on-merge apply`, never with
  `--prefer`, and never with a stored token. The cookbook has a GitHub
  Actions recipe. (#986)
- Added delete propagation to the `ai-memory-wikisync` companion with
  `sync --propagate-deletes` (#986, slice 4): a file deleted in the repository
  deletes its server page through `memory_delete_page`, and a page deleted on
  the server deletes its file, when the other side is unchanged since the last
  sync. A delete against an edit is a conflict that `--prefer` resolves, more
  than `--max-deletes` (default 10) refuses the run, and a pinned page is
  deleted only with `--prefer repo`. Every sync write and delete now carries
  the page version it was planned against, so a page changed during the run is
  reported and left alone while the rest apply, and `sync --apply` refuses a
  server older than 3.0. Without the flag deletes are still only reported.
  (#986)
- Changed `ai-memory doctor` to report three silent capture failures: an
  unreachable server (reported instead of aborting the check), a hook spool that is full and
  evicting undelivered events, and installed ai-memory Codex hooks that Codex
  skips because they are untrusted or changed since they were trusted (asked
  of Codex itself through `codex app-server`). `ai-memory status` no longer says
  queued events will be delivered once the spool has started evicting them.
- Added two-way sync to the `ai-memory-wikisync` companion (#986, slice 3):
  `sync` imports repository edits and new pages through the public
  `memory_write_page` MCP tool and exports server edits, comparing each
  page with the last sync. A page changed on both sides is a conflict until
  `--prefer repo` or `--prefer server`; deletes are reported, not synced.
  It is a dry-run without `--apply`, refuses files without frontmatter,
  refuses to overwrite server pages whose metadata a write would clear, and
  re-reads each page right before writing it. An export, or an import's
  rewrite of the repository file, is skipped and reported when that file
  changed during the run, and the run exits non-zero. (#1164)
- Changed `finalize-session --agent antigravity-cli` to replay the session's
  typed prompts from `agy`'s `history.jsonl` before its synthetic session-end, so
  live Antigravity sessions, whose hooks carry no prompt event, get a summary
  page titled by the first prompt, a handoff with "Started/Last", and prompts
  that `memory_query` and `memory_recent` can find. Only lines whose
  conversation and workspace match the session are read; each prompt carries
  the key `backfill` mints for it, so a repeated `--reopen` stores it once and a
  prompt typed after the first finalize arrives with the next one. A checkout
  the capture allowlist does not admit and `--all-owners` runs replay nothing,
  and a missing `history.jsonl` only warns. (#1160)
- Added `copilot` (alias `copilot-cli`) to `ai-memory run`, which manages
  GitHub Copilot CLI as a workstream harness: a fresh session gets a generated
  `--session-id`, a returning one is resumed with `--resume=<id>`, user
  selectors (`--resume`, `--continue`, `--session-id`, `--connect`) win,
  utility subcommands pass through, and `--yolo` maps to Copilot's native
  `--yolo`. Visible messages, tool calls and results, and compaction summaries
  are imported read-only from `$COPILOT_HOME/session-state/<uuid>/events.jsonl`
  (system prompts, hidden reasoning, hook output, and telemetry are excluded),
  and the existing SessionStart hook delivers the workstream context. The
  first managed launch auto-wires Copilot's hooks and MCP, and `doctor` now
  counts its local sessions. Verified against Copilot CLI 1.0.92. (#1040)
- Made GitHub Copilot CLI a first-class routing target:
  `install-skills --agent copilot-cli` (and `install-instructions
  --skills-agent copilot-cli`) writes the managed Agent Skills to the
  repository's `.github/skills` or, globally, to `$COPILOT_HOME/skills`
  (default `~/.copilot/skills`); `memory_install_self_routing` returns
  `copilot_cli` filename and skill-root hints; the routing snippet, the
  routing-install skill, and the MCP instructions name Copilot CLI with
  `AGENTS.md`; and `uninstall` sweeps both Copilot roots, removing only
  marker-bearing ai-memory skills. (#1040)
- Added `ai-memory recover` and a bounded local recovery journal for server
  outages. Offline managed launches now record only uniquely correlated native
  session locators; recovery quarantines overlapping spool entries before exact
  `/hook/batch` transcript replay, journals harnesses without transcript export
  as spool-only without calling their exporter, retains bounded recovery dedup
  keys with their sessions,
  fails closed on terminal drops, and lets only the original owner finish an
  expired unsuperseded managed run through exact idempotent replay. Backfill
  and recovery replay now use reserved `recovery_*` idempotency keys, so
  re-running `backfill --force` over sessions imported by ai-memory ≤2.6.0 (or
  plain-backfilling a recovery-replayed session) can duplicate those older
  observations. Every spool drain path deletes an event the server answered
  `dropped_*` or `resumed` instead of re-sending it each pass, and a hook
  that finds the spool's capacity lock busy waits up to 50 ms and then spools
  the event anyway. (#1125)
- Added `AI_MEMORY_LLM_COMPAT_DISABLE_THINKING` for the `openai-compat`
  provider (opt-in, off by default, ignored by every other provider): when
  set, every chat request carries
  `chat_template_kwargs: {"enable_thinking": false}`, so thinking-capable
  local engines (vLLM / SGLang serving Qwen3-class models) spend the output
  budget on the structured payload instead of a reasoning pass. (#1130)
- Added the `cursor` LLM provider. Consolidation calls the logged-in Cursor
  Agent CLI (`agent --print --mode ask`) so a Cursor subscription can drive
  summaries without an API key. The default model is `cursor-grok-4.6-high`
  ("Grok 4.6"). `AI_MEMORY_CURSOR_AGENT` overrides the binary. The provider never passes
  `--yolo` or `--force`, because the prompt is captured session text, and
  runs `agent` with an allowlisted environment, so it never inherits
  `AI_MEMORY_AUTH_TOKEN` or provider keys. (#1127)
- Added `applies_to` and `enforced_by` arguments to `memory_write_page`, and
  `--applies-to` / `--enforced-by` to `ai-memory write-page`, for profile
  entries. Both fields were documented as profile-entry frontmatter, but no
  tool could set them, so scoping an entry to a stack or keeping it out of the
  digest meant editing the wiki file by hand, and the next tool rewrite of the
  entry dropped the value. A tag the profile cannot detect in any project
  (`typscript`) is refused instead of silently hiding the entry, and both
  arguments are refused on any page the digest does not read: one outside
  `profile/`, or a `profile/` path in an ordinary project. (#1178)
- Added the server version to the footer of every signed-in `/web` page (the
  public login and change-password pages leave it out), on the right
  side opposite "ai-memory · read-only", so you can tell which build a browser
  tab is talking to without running `ai-memory status`. (#1171)
- Added `install-mcp --client dsh` for the DeepSeek Harness (aliases
  `deepseek-harness` and `deepseek_harness`). DSH keeps its MCP client in
  a Cordis profile patch rather than a fixed config file, so the command prints a
  ready-to-merge `- insert:` fragment for `@deepseek-ai/dsh-mcp-client` and
  refuses `--apply`. (#1193)
- Added agentmemory import to the `ai-memory-importer` companion.
  `agentmemory-vault` reads its Obsidian vault export; `agentmemory-export` reads its `ExportData`
  JSON file, from disk only, and needs a mapping file from agentmemory's
  project names (or exact session working directories) to ai-memory
  workspaces and projects. `--apply` refuses to run while any record is
  unmapped. Pages land under `imported/agentmemory/` (`--dest-prefix`), never
  under `sessions/` or another reserved family, and links to pages that were
  not imported become plain text. Every write goes through `memory_write_page`
  with `create_only` or `expected_page_id`, and the importer refuses servers
  older than 3.0. A memory's versions are written oldest first so ai-memory
  keeps the supersession chain, and `forgetAfter` becomes `expires_at`. Each
  page carries a stable UUIDv5 ingest key, so an interrupted import resumes
  without duplicates and a rerun writes nothing. Text is redacted before
  anything is planned or sent. Observations are dropped unless
  `--replay-observations` replays them as `external-import` sessions through
  `/hook/batch`, and records with no ai-memory counterpart are counted in the
  manifest. The cookbook has a "Coming from agentmemory" section.
- Added an agentmemory residue check to `ai-memory doctor`. It reports
  agentmemory configuration left behind after a migration: an MCP server entry in any harness config `install-mcp` knows (or
  in a project's `.mcp.json`, `.cursor/mcp.json`, `.gemini/settings.json` or
  `.vscode/mcp.json`), and agentmemory guideline blocks in rules files such as
  `AGENTS.md`, `GEMINI.md`, `.cursor/rules/` and `.kiro/steering/`. It names
  each file and the key or lines, prints the fix, and warns when a block names
  `memory_consolidate`, which ai-memory also has with different arguments. The
  check only reads; it never edits or deletes another tool's files. `doctor
  --json` carries the findings as `agentmemory_residue`.
- Added `ai-memory auth enable`, which turns on bearer auth for an install
  created without it. It reuses or creates an owner-only token at
  `<data_dir>/auth-tokens/default`, records it in `config.toml`, gives the
  installed hooks the token when they hold no other credential, and
  re-registers every MCP client whose `ai-memory` entry points at this server
  the way `install-mcp` now wires a token-file install. It lists each client
  it changed, each entry for another server it left alone, and anything that
  needs a manual change. Running it again changes nothing, and the token is
  never printed or written into a harness config. Restart the server
  afterwards.
- Added `ai-memory mcp-bridge --no-session-id`, a plain stdio-to-HTTP MCP
  bridge for any client that runs local commands. It authenticates with the
  token from config (`AI_MEMORY_AUTH_TOKEN`, `[auth] bearer_token`, or the
  file `[auth] bearer_token_file` names), forwards no session identity (the
  client passes `workspace` and `project` like any static MCP client, and an
  inherited `CLAUDE_CODE_SESSION_ID` is ignored), and exits at once with
  `401 Unauthorized` when the server refuses it. Without the flag the bridge
  keeps Claude Code's session forwarding and still refuses to start without
  `CLAUDE_CODE_SESSION_ID`.
- Added the `[auth] bearer_token_file` config key (env
  `AI_MEMORY_AUTH__BEARER_TOKEN_FILE`): a file holding the root bearer token,
  read once at startup. A relative path resolves against the data dir.
  `AI_MEMORY_AUTH_TOKEN` still takes precedence; setting the key together with
  `[auth] bearer_token` is a startup error, and a server whose configured file
  is missing or empty refuses to start. A token read from the file is never
  written into a harness config: `install-mcp` registers Claude Code through
  the session-aware `ai-memory mcp-bridge` (Muse Code always gets the bridge,
  as `mcp-bridge --agent muse`), gives Codex and Prime Agent a
  reference to `$AI_MEMORY_AUTH_TOKEN`, and writes every other client a stdio
  entry for `ai-memory mcp-bridge --no-session-id` in that client's own config
  format (OpenCode, OpenCode 2, Cursor, Claude Desktop, Gemini CLI, OpenClaw,
  OMP, Antigravity CLI, Zero, Devin, Grok, Kimi Code, Kiro CLI, Command Code,
  Copilot CLI, Swival, VS Code, Zed; DeepSeek Harness's printed
  patch too). Only ZCode, whose config keeps HTTP entries only, is refused with
  the manual option. `uninstall` recognises these entries.
  `install-hooks --apply` stores the token in the hook credential files only.
- Changed `ai-memory status` and `ai-memory doctor` to show the server's auth
  posture, and for an unauthenticated loopback server print
  `auth: none (loopback)` with the fix, `ai-memory auth enable`.
- Added a server-side drop list for tool events: `[ingest]
  drop_tool_use_id_prefixes` and `drop_tool_names` (both empty by default, at
  most 64 entries of 128 characters). A PreToolUse or PostToolUse event whose
  tool-call id starts with a listed prefix, or whose tool name matches
  exactly, is answered with 202 and counted as a policy drop in `/hook` and
  `/hook/batch`, before it is sanitized, rate-limited or stored. The id and
  name are read from each harness's own fields (Claude Code's `tool_use_id`,
  OpenCode's `callID`, Hermes's `extra.tool_call_id`, and so on). The lists
  apply to every project on the server. (#1241, #1244)
- Added `--project-id` to `purge-project`, `rename-project` and
  `move-project` (and `project_id` to their admin endpoints), as an
  alternative to the project name. A legacy twin row whose name collides with
  another project's `legacy_name` (the empty leftover an older migration
  leaves behind) was refused as ambiguous by name, so it could not be purged
  or renamed. The id is looked up inside the named workspace: sending both or
  neither is a 400, a malformed UUID is a 400, and an id that names no project
  in that workspace is a 404. `list-projects` now prints each project's id so
  an operator can copy it, and `GET /api/v1/projects` rows carry
  `workspace_id` and `project_id` (hidden with the row for a restricted
  project). (#1208, #1226)
- Added `ai-memory project init`, which creates a `.ai-memory.toml` marker at
  the current worktree root (or the current directory outside Git) after
  asking for `workspace` and `project`. The defaults are the scope the CLI and
  hooks already resolve for the checkout, so accepting them keeps the memory
  where it is. It writes only those two keys, needs an interactive terminal,
  and never overwrites an existing marker. (#1227)
- Added first-class Factory Droid CLI support. `install-mcp --client droid`
  (alias `factory-droid`) merges an HTTP entry into `~/.factory/mcp.json`,
  with the URL written literally and a bearer referenced as
  `Bearer ${AI_MEMORY_AUTH_TOKEN}`: Droid expands variables in headers but
  never in the URL.
  `install-hooks --agent droid` merges native
  `ai-memory hook --event … --agent droid` commands for seven events into
  `~/.factory/hooks.json`, keeps your own entries, changes nothing on a
  re-run, and refuses to create that file while `~/.factory/settings.json`
  holds hooks, which Droid would then stop reading. Sessions are recorded as
  agent `droid` (migration V78). The `SessionStart` hook delivers the pending
  handoff, and Droid's own `SessionEnd` closes the session. Droid's `Read`,
  `Create`, `Edit`, `ApplyPatch`, `LS`, `Grep`, `Glob` and `Execute` tools
  map to the file, search and shell families, so `[capture] ignore_paths`
  applies to them: verified against the Droid 0.240.0 tool schemas; no
  tool-call id in Droid payloads. `setup-agent --agent droid` prints the
  hook config and `uninstall` removes both entries. (#1240)
- Added first-class Meta Muse Code support. `install-hooks --agent muse`
  (aliases `muse-code`, `musecode`) merges native
  `ai-memory hook --event … --agent muse` commands for eight events
  (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`,
  `PostToolUseFailure`, `PreCompact`, `Stop`, `SessionEnd`) into the `hooks`
  key of `${XDG_CONFIG_HOME:-~/.config}/muse/settings.json`, with an empty
  matcher, a 30-second timeout and the server URL and data dir baked in,
  since Muse runs hooks with a cleared environment. It keeps
  `"schema_version": 1`, every other key and your own hooks, writes a backup
  when it changes the file, and changes nothing on a re-run. Sessions are
  recorded as agent `muse` under Muse's own session id (migration V80). The
  `SessionStart` hook delivers the pending handoff through
  `hookSpecificOutput.additionalContext`, the `SessionStart` and
  `UserPromptSubmit` hooks print nothing when there is nothing to deliver
  (Muse adds that stdout to the model's context), and Muse's own `SessionEnd`
  closes the session. Muse's `read_file`, `write_file`, `edit_file`,
  `apply_patch`, `search`, `bash`, `monitor`, `web_fetch` and memory tools map
  to the file, search and shell families, with a relative `path` resolved
  lexically against `cwd`, so `[capture] ignore_paths` and the server drop
  list apply; Muse's `tool_use_id` is kept as the call id. `SubagentStart` and
  `SubagentStop` are not wired, because Muse fires them every turn for its
  built-in reminder observers. `install-mcp --client muse` now writes a stdio
  `ai-memory mcp-bridge --agent muse` entry with `"mode": "optional"` and the
  install's `--data-dir`, replacing the streamable-HTTP entry, so Muse is a
  session-aware client: the new `mcp-bridge --agent muse` forwards
  `MUSE_SESSION_ID` and reads no other harness's variable (`--agent
  claude-code`, the default, reads only `CLAUDE_CODE_SESSION_ID`). The entry
  goes under `mcpServers`, or under the legacy `mcp_servers` when the file
  already uses it, never both; a file holding both maps, which makes Muse
  ignore every MCP server, is refused and reported by `doctor`. The settings
  path follows `XDG_CONFIG_HOME`. The Claude Code plugin launcher records an
  event as `muse` when Muse runs it (`MUSE_PLUGIN_ID` with `MUSE_SESSION_ID`),
  skipping the events the Muse settings hooks deliver, its subagent events and
  folderless sessions. `setup` detects Muse by its config or data directory,
  `setup-agent --agent muse` prints the hook config, `doctor` reports the Muse
  wiring, `uninstall` removes the hooks and the entry from either map, the
  Docker wrapper forwards `MUSE_SESSION_ID`, and the routing snippet lists
  Muse Code among the `AGENTS.md` harnesses. Verified offline against Muse
  Code 1.4.7 hook payloads, and end to end with the real Muse binary in an
  isolated network namespace against a stand-in model provider: capture of
  all eight events, exclusions on relative and absolute paths, MCP calls
  routed by session, handoff injection and the timeout unit. Not verified:
  interactive `SessionStart` sources and `SessionEnd` reasons, `PreCompact`
  payloads, `apply_patch` and `monitor` input shapes, macOS and Windows paths,
  and the plugin from the marketplace, which Muse Code 1.4.7 refuses to
  install because its `.mcp.json` uses `${user_config.*}` placeholders.
- Added an optional TypeScript client SDK in `companions/ai-memory-ts` for
  programs that are not coding-agent harnesses: custom agents, bots, editor
  and app extensions, scripts and CI jobs. `AiMemoryClient` wraps the page,
  query, status, recent, handoff, message, briefing, explore,
  session-observation and feedback tools, the read-only `/api/v1` routes (with
  cursor paging and `ETag` revalidation) and `GET /identity`, with typed
  results, a typed error taxonomy and scope checks before any request.
  `pages.update` reads a page, applies a change and writes it back guarded by
  `expectedPageId`, keeping the page's metadata. A separate
  `ai-memory-ts/admin` entry point covers checkpoints, page restore and
  session or project purges, which default to a dry run and need both
  `dryRun: false` and `confirm: true` to delete. The SDK has no runtime
  dependencies, needs Node 22 and a 3.0.0 server, and is built from a checkout
  for now; it is not published to npm and is never part of the server's
  tarballs, Docker image, Homebrew, AUR, RPM or Nix packages, which
  `scripts/check-native-packaging.sh` now enforces. CI runs it against the
  server built from the same commit, including a schema drift test that fails
  when an MCP tool changes without an SDK update. See
  `companions/ai-memory-ts/README.md` and `docs/design-client-sdk.md`. (#1165)

### Changed
- Documented the 2.x to 3.0 upgrade in `docs/upgrading-to-3.0.md`: what
  changes, what replaces the removed token commands, the backup, upgrade and
  check steps, and how to roll back by restoring the backup with the 2.x
  binary. README, `docs/install.md` and `docs/MIGRATION-2.0.md` link to it.
- Changed the web UI's project sidebar to link each folder to its namespace
  listing with a page count, and to show only its five most recently updated
  pages with a "View all N" link. The namespace listing now sorts by recent
  update or by title and shows 25 pages at a time with previous and next links
  (`?sort=title&page=2`). (#1247)
- Changed scoped `/api/v1/search` (a single `workspace` + `project`, or
  `scopes`) to rank with the same hybrid ranker as `memory_query` instead of
  FTS5 alone, so it returns the same order as `memory_query`, and `rank` is
  now the fused rank. Cross-project search without a scope is unchanged.
- Documented hand-written MCP recipes for Warp, Cline, Kilo Code, Goose,
  Qwen Code and OpenHuman in `docs/install.md`, and listed them in `docs/support-matrix.md` as `MCP-only (documented)`: each recipe follows
  the client's own documentation at a named version and has not yet been run
  end to end. Aider is not listed because it has no MCP support.
- Published `docs/benchmarks/longmemeval-s-decomposition-2026-10-12.md`, which
  splits the LongMemEval-S retrieval number into capture cost, ranking quality
  and harness artifacts, and records what the observation stream recovered
  (zero-LLM FTS `hit@5` 0.662 → 0.951 and local embeddings 0.800 → 0.945 on
  all 470 questions). The benchmark,
  evals and comparison docs no longer blame the 2 KB excerpt cap for the gap
  (pages holding exactly the captured text score 0.968 against 0.972 for whole
  sessions) and no longer attribute agentmemory's 0.967 to LongMemEval-S: it is
  the grep baseline on agentmemory's in-house corpus, and its LongMemEval-S
  figure is 95.2% from a component harness with the reranker disabled, not
  like-for-like with ai-memory's pipeline numbers. `docs/comparison.md` gains a
  "From agentmemory" migration note.
- Changed `ai-memory init` on a fresh data dir (no config file and no
  database yet) to create a root bearer token at
  `<data_dir>/auth-tokens/default` and record `[auth] bearer_token_file`, so
  a new install's server requires the token on every route except `/healthz`.
  The hooks, the CLI and `ai-memory mcp-bridge` read it from the data dir;
  client commands of a packaged install, whose config lives outside the data
  dir, find it there too when they read no config file and target a loopback
  server. Existing installs are unchanged and keep running without auth until
  `ai-memory auth enable`; so is an `init` that finds a database or a bearer
  supplied another way. `uninstall` keeps this token, since it is the
  server's credential. The Docker wrapper hands a host command (`install-hooks`,
  `mcp-bridge`, `run`) the token of a server initialized on its volume as an
  owner-only file that `install-hooks` copies from the volume, never on a
  command line. The wrapper deletes that host copy when `install-hooks` finds
  no token in the volume and after a successful `uninstall --apply`. With no human accounts the built-in web UI answers a browser
  with a Basic sign-in prompt instead of redirecting to a login form that
  could not succeed: any username, and the token file's contents as the
  password. `ai-memory setup` prints that URL and the file to read, never the
  token. The macOS menu bar app reads the token from its data dir when none is
  saved in Settings, so an install it initialized turns green without pasting
  anything.
- Changed `ai-memory-wikisync` files to carry a small frontmatter (`title`,
  plus `tags`, `pinned` and a non-default `tier` when set) above the body,
  so metadata survives a round trip. The first run after upgrading rewrites
  unedited files of an earlier export in place. (#1164)
- Changed the header search box in `/web` to search the project you are
  viewing. On a project, page, namespace or history view it now sends
  `workspace` and `project` with the query, and its label and placeholder name
  the project. The search page gained a "Search in" selector (`scope=<workspace>/<project>`)
  that lists only the projects the viewer may read, an "in workspace/project ×"
  chip that clears the scope, a breadcrumb, and a "Search all projects" button
  when a scoped search finds nothing. (#1245)

### Removed
- Removed the 1.x compatibility-token commands `ai-memory user add`,
  `user expire`, `user revive` and `user rotate-token`, and their admin
  endpoints `POST /admin/users` and `POST
  /admin/users/{name}/expire`, `/revive` and `/rotate-token`. They were
  deprecated in 2.0. Tokens they issued keep authenticating after the upgrade
  as ordinary API keys with the label `legacy-user-token`: list them with
  `ai-memory api-key list`, replace one with `api-key rotate <id>` and retire
  one with `api-key revoke <id>`. A token expired before the upgrade stays
  refused. Add people with `user add-human` and machine credentials with
  `api-key add`. Migration V79 drops the unused `users.token_hash` and
  `users.token_expired_at` columns and the triggers that mirrored them into
  `api_credentials`, so user records from `/admin/users` and `ai-memory user
  list --json` no longer carry `token_expired_at`, and `user list` no longer
  shows an `expired` status.
- Removed the `OPENCODE_ZEN_BASE_URL` constant from the `ai-memory-llm`
  crate, deprecated since 2.1.0; use `OPENCODE_GO_BASE_URL`, which holds the
  same URL. The `opencode-zen` provider alias is unchanged.

### Fixed
- Fixed SessionEnd consolidation repeating the same expensive prompt on the
  durable queue when the structured LLM response fails deterministically: a
  truncated or empty response, malformed JSON, or an unexpected response
  shape now ends the queue on the first attempt, keeping the heuristic page
  the hook already wrote; pre-send connection and capacity (`503`) failures
  retain the bounded backoff. (#1131)
- Fixed structured LLM responses stopped at the output budget
  (`finish_reason = "length"`) or returned without usable content: they now
  fail with redacted terminal errors, without copying the response. (#1130)

### Security
- Fixed HTTP Basic sign-in to the web UI minting a 30-day `ai_memory_auth`
  cookie that held the root bearer token. Basic sign-in sets no cookie now;
  a cookie set by an older build keeps working until human auth is enabled.
- Fixed `memory_query`, `/web/search` and `/api/v1/search` showing another
  operator's captured observations on a multi-user server. Observation
  excerpts, the observation ids in `explain`, and raw-observation fallback
  hits now come only from sessions the caller may read under the
  session-timeline owner rule. Another operator's observations still rank
  shared session pages.

[Unreleased]: https://github.com/akitaonrails/ai-memory/compare/v3.8.7...HEAD
[3.8.7]: https://github.com/akitaonrails/ai-memory/compare/v3.8.6...v3.8.7
[3.8.6]: https://github.com/akitaonrails/ai-memory/compare/v3.8.5...v3.8.6
[3.8.5]: https://github.com/akitaonrails/ai-memory/compare/v3.8.4...v3.8.5
[3.8.4]: https://github.com/akitaonrails/ai-memory/compare/v3.8.3...v3.8.4
[3.8.3]: https://github.com/akitaonrails/ai-memory/compare/v3.8.2...v3.8.3
[3.8.2]: https://github.com/akitaonrails/ai-memory/compare/v3.8.1...v3.8.2
[3.8.1]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.8.1
[3.8.0]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.8.0
[3.7.8]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.7.8
[3.7.7]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.7.7
[3.7.6]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.7.6
[3.7.5]: https://github.com/akitaonrails/ai-memory/compare/v3.7.4...v3.7.5
[3.7.4]: https://github.com/akitaonrails/ai-memory/compare/v3.7.3...v3.7.4
[3.7.3]: https://github.com/akitaonrails/ai-memory/compare/v3.7.2...v3.7.3
[3.7.2]: https://github.com/akitaonrails/ai-memory/compare/v3.7.1...v3.7.2
[3.7.1]: https://github.com/akitaonrails/ai-memory/compare/v3.7.0...v3.7.1
[3.7.0]: https://github.com/akitaonrails/ai-memory/compare/v3.6.7...v3.7.0
[3.6.7]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.6.7
[3.6.6]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.6.6
[3.6.5]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.6.5
[3.6.4]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.6.4
[3.6.3]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.6.3
[3.6.2]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.6.2
[3.6.1]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.6.1
[3.6.0]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.6.0
[3.5.2]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.5.2
[3.5.1]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.5.1
[3.5.0]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.5.0
[3.4.7]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.4.7
[3.4.6]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.4.6
[3.4.5]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.4.5
[3.4.4]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.4.4
[3.4.3]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.4.3
[3.4.2]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.4.2
[3.4.1]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.4.1
[3.4.0]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.4.0
[3.3.3]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.3.3
[3.3.2]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.3.2
[3.3.1]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.3.1
[3.3.0]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.3.0
[3.2.10]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.10
[3.2.9]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.9
[3.2.8]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.8
[3.2.7]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.7
[3.2.6]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.6
[3.2.5]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.5
[3.2.4]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.4
[3.2.3]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.3
[3.2.2]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.2
[3.2.1]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.1
[3.2.0]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.2.0
[3.1.2]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.1.2
[3.1.1]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.1.1
[3.1.0]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.1.0
[3.0.1]: https://github.com/akitaonrails/ai-memory/releases/tag/v3.0.1
[3.0.0]: https://github.com/akitaonrails/ai-memory/compare/v2.6.7...v3.0.0
