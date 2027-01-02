# Changelog

All notable changes to the TypeScript SDK are documented here. The SDK
versions independently of the ai-memory server.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `messages.listSummaries` lists the same mail as `messages.list` without
  bodies and evidence (sent as `include_body=false`), with `bodyChars` and
  `evidenceChars` in their place. (#3551)
- `AdminClient.purgeSession` reports `messagesDeleted`,
  `transcriptEventsCleared`, `transcriptEventsSkipped` and
  `transcriptSegmentsDeleted`, each `0` from a server that predates them, and
  `transcriptSegmentsFailed`, empty from one. (#3279)
- `api.search` and `api.searchExplain` accept `kind`, `tier`, `pathPrefix`
  and `tag` on scoped searches. The server filters pages before ranking. (#3209)
- `briefing` accepts `includeLeaseState`; each recent session then
  carries `leaseState` (`current`, `expired`, `finished` or `unknown`) read
  against the briefing's `observedAt`. (#3013)
- `messages.receipt` asks whether this session claimed `messageId`, for a pop
  whose response was lost (sent as `memory_message_list`'s `receipt_for`). It
  returns `claimed_by_caller` with `claimedAt`, or `unknown`. (#3012)
- `api.usage` and `api.sessionUsage` read the dashboard's token usage with its
  `calls_*` filters, `api.retrievals` a session's recorded retrievals,
  `api.searchExplain` the search with its recall trace, `api.workstreams` the
  root-only managed-workstream overview and `api.pendingCounts` pending inbox
  counts per readable project, through the new read-only `/api/v1` routes.
  (#3022)
- `pages.patch` accepts `pinned` to pin or unpin a page, and `edits` may be
  omitted or empty when it is set. (#2959)
- `messages.send` accepts `broadcast` to queue mail that every session of the
  recipient project can pop once, refuses it together with `toSession`, and
  returns `broadcast`. Listed and popped messages expose `broadcast` and, for
  a session the server recognises, `claimedByCaller`. (#2855)
- `messages.list` accepts `claimableOnly` (sent as `claimable_only`), with
  optional `agent` and `sessionId`, to list only the inbox mail this session
  could claim with `messages.pop`. (#2856)
- `messages.send` accepts `expiresAt` (sent as `expires_at`), an RFC 3339
  instant or a `YYYY-MM-DD` date after which the server stops delivering the
  message, and returns the stored `expiresAt`. Listed and popped messages
  expose `expiresAt`. (#2857)
- `handoffs.list` accepts `state`, `acceptedBySession` and `after` and returns
  `hasMore` and `nextAfter`; the new `handoffs.history` reads the same listing
  as lifecycle metadata only (`metadata_only`). Handoff rows from both
  `handoffs.list` and `api.handoffs` expose `fromSessionId` and
  `acceptedBySession`. (#2733)
- `pages.patch` accepts `global: true` (sent as `scope: "global"`) to patch a
  page in the reserved global scope, matching `pages.read`. (#2362)
- `messages.list` accepts `afterId` (sent as `after_id`) to page the pending
  queue with the last id from the previous page. (#2295)
- `observations` documents the server's new `session_id: "current"`: the
  server resolves it only for a request carrying the caller's hook session
  id, which this client does not send, so SDK callers pass the id. (#1983)
- `pages.write`, `pages.writeBatch` and `pages.update` accept `sourceFiles`
  (sent as `source_files`), the repository files a page describes with the
  commit it was checked against; `pages.update` carries it over. (#1957)
- `messages.send` and `handoffs.begin` return `truncated` and
  `truncatedFields` when the server cut any of the sent text to its size caps:
  `originalChars` / `storedChars` per field, plus `originalItems` /
  `storedItems` for handoff lists. Both stay `undefined` when nothing was cut.
  (#2411)
- `recent` accepts `pathPrefix` (sent as `path_prefix`), matching the server's
  new `memory_recent` argument that lists one page family before the limit. (#2501)

### Fixed

- Fixed `api.search` and `api.searchExplain` treating
  `null` filters and limits as the string `"null"` on GET requests. JavaScript
  callers can now omit these values with `null` on every search path. (#3278)

- Fixed `api.search` and `api.searchExplain` silently ignoring
  `includeExpired: true` or `includeSuperseded: true`. Both methods now
  raise `ArgumentError` and point to `memory.query`. (#3554)

- Fixed `api.observations`, `api.usage`, and `api.sessionUsage` sending
  null filters and paging options from JSON. These could hide all matches,
  trigger an HTTP 400 response, or throw a `TypeError` for `kinds`. (#3357)

- `pages.update` now refuses pages carrying `consolidated_by: "agent"` (an
  agent-curated session summary) with `ProtocolError` before calling the
  change function, pointing callers to `pages.patch`. Rewriting such a page
  through `pages.write` dropped the marker and let automatic `SessionEnd`
  consolidation overwrite the edit. (#3369)

- `api.search` and `api.searchExplain` now reject a nonblank `asOf` before
  sending a request. Reusing a historical query could return current pages. (#3405)

- Rejected non-boolean `createOnly` values in `pages.write` before sending
  a request. A string such as `"true"` could let a write replace an existing
  page. (#3448)

- `pages.update` now refuses to drop a relation name or a source-file key
  that a write cannot carry, such as `depends_on` or a `lines` range. It
  raises `ProtocolError` unless the change replaces or clears the field. (#3328)

- Stopped `pages.update` from erasing scalar or list frontmatter during a
  body edit. It now raises `ProtocolError` before calling the change function. (#3331)

- `pages.update` now refuses to drop a supported metadata field whose value
  has an incompatible type. A body edit could erase every tag when a YAML
  list included a number. The caller can replace or clear the field explicitly. (#3228)

- Rejected an invalid `timeoutMs` before starting MCP initialization for
  wrapped tool calls and `callTool`. These calls used to start a handshake
  even though they failed with `ConfigError`. (#3541)

- Kept the shared tool list and cached capabilities when a caller requested
  a refresh with an already aborted signal or an invalid timeout. (#3487)

- Checked pending calls against the refreshed tool list when
  `capabilities({ refresh: true })` replaced the session before dispatch.
  A conditional write could previously reach a server that ignored its guard. (#3185)

- Rejected `asOf` with `global: true` or `scopes` in `query`. The client used
  to drop the historical cutoff and return current results. (#1519)

- Fixed incomplete handoff listings when a root caller reused the wrong
  owner option. `api.handoffs` now points to `allOwners`, and
  `handoffs.list` and `handoffs.history` point to `anyOwner`. (#3543)

- Fixed `api.handoffs` silently ignoring `after` and `acceptedBySession`.
  It now raises `ArgumentError` and points to `handoffs.list` or
  `handoffs.history`. (#3458)

- Kept the refreshed `capabilities()` result cached when an earlier probe
  finishes after the refresh.

- Fixed pending calls receiving an error from a superseded `initialize` or
  `tools/list` request after a refresh. They now use the current session. (#3542)

- Waited for the active MCP handshake during a capability refresh so a
  superseded response cannot send a call without a stateful session ID. (#2047)

- Fixed HTTP 414 errors in `api.search` and `api.searchExplain` by sending
  long project and global searches in a JSON request body. (#3186)

- `pages.update` preserves profile stack filters and enforcement metadata on
  a body edit. `pages.write` and `pages.update` accept `appliesTo` and
  `enforcedBy` for profile entries. (#2207)

- `pages.writeBatch` now rejects entries that set `appliesTo` or `enforcedBy`.
  Reusing a single-page input could silently clear both profile fields. (#3394)

- Pinned TypeDoc's transitive `minimatch` to `^11.0.25` (`11.0.25`), which fixes
  GHSA-g3hv-75wg-m249, GHSA-cf2h-pxjq-68xw and GHSA-p9q2-3w37-w9wr while
  preserving the generated API documentation on Node 22 and 24.

- Capability initialization is owned by the client rather than its first
  caller. Concurrent callers now wait with independent abort signals and
  deadlines; cancelling one does not fail or delay the others. (#1815)

- Initialized the MCP session before the first `callTool`, so raw tool calls
  work with `--http-stateful` without a preceding wrapped call. Raw calls
  still skip `tools/list` and schema checks. (#1816)

- Restored `pages.read` and `pages.update` compatibility with servers that
  predate the section metadata added in 3.3.0.

- `api.page` accepts literal `%2e` and `%2e%2e` segments in stored page paths. (#2217)

### Added

- `briefing` takes `recentSessionsLimit` (default 5, max 50), matching the
  server's new `memory_briefing` argument for seeing every active harness in a
  busy project. (#1934)

- `messages.send` takes `toAgent`, the registered harness that may claim the
  message in the recipient project, and `fromAgent`, the sending harness for a
  client whose session does not record it, matching the server's new
  `to_agent` and `from_agent`. (#1935)
- `pages.resolveWriteTarget` preflights an exact existing writable project by
  name or stable id, and `pages.writeBatch` commits up to 100 conditional page
  versions atomically. These wrappers cover the bulk-import tools added for
  ai-memory 3.4.

- Decoded optional query-answer context admission receipts as `answerContext` (#1684).

- `query` takes the server's `memory_query` page filters: `kind`, `tier`,
  `pathPrefix` and `tag`, in every search mode.

- `messages.pop` takes `agent`, the harness claiming harness-addressed mail,
  and `Message` carries `toAgent` (`null` for shared project mail), matching
  the server's new `to_agent` addressing.

- `pages.read` takes `maxChars`, and `Page` carries `truncated` and
  `totalChars`, matching the server's new `memory_read_page` size cap. Both are
  `undefined` against a server that predates it. The documented `observations`
  defaults are now 20 rows of 1000 characters.

## [0.1.0]

### Added

- First release (unpublished; build from a checkout). `AiMemoryClient` wraps
  the page, query, status, handoff, recent, message, briefing, explore,
  session-observation and feedback tools, plus the read-only `/api/v1` routes
  with cursor paging and `ETag` revalidation, `GET /identity` and capability
  probing. `pages.update` is a read-modify-write helper guarded by
  `expectedPageId`. `AdminClient` (from `ai-memory-ts/admin`) lists
  checkpoints, restores pages and purges sessions or projects, with dry runs
  by default. Requires ai-memory 3.0.0 or newer and Node 22 or newer. (#1165)
