# Use ai-memory from your tool

Any tool can use ai-memory over MCP to save knowledge, search it and pass context
between executions. Native lifecycle hooks are optional. A tool that also hosts
an agent harness can send that harness's lifecycle events through HTTP.

## Use the TypeScript SDK

Programs in TypeScript or JavaScript can use the optional client SDK in
[`companions/ai-memory-ts`](../companions/ai-memory-ts/README.md) instead of
building JSON-RPC requests by hand. It wraps the calls on this page with typed
results and typed errors, checks scope before sending, and keeps the
conditional-write, handoff and lifecycle rules below. It is built from a
checkout for now. The `curl` recipes on this page remain the
language-neutral reference.

## Connect and choose a scope

Connect to `/mcp` using Streamable HTTP. The default transport is stateless:
requests do not need an `Mcp-Session-Id`. A server started with `--http-stateful`
requires the MCP session handshake instead.

Use a user API key for machine requests. See [users.md](users.md) for issuing
keys and granting project access. A dedicated tool identity suits an independent
client. A producer replacing native capture must use the same operator and
native session identity as the harness's remaining integration. See the
[external lifecycle guide](external-lifecycle.md) when sending those events.

Static MCP clients pass `workspace` and `project` together on every
project-scoped call. Read their names from `.ai-memory.toml` or operator
configuration. Session-aware clients may omit both only when they forward the
real lifecycle session ID on every request. See [auto-scope.md](auto-scope.md).

## Save, query and hand off through MCP

These examples use a disposable `demo/app` scope. Set `AI_MEMORY_SERVER_URL` to
the server URL and `AI_MEMORY_AUTH_TOKEN` to your machine key. On an intentional
unauthenticated loopback server, omit the Authorization header.

```bash
mcp() {
  curl --silent --show-error --fail-with-body \
    "${AI_MEMORY_SERVER_URL%/}/mcp" \
    -H 'Content-Type: application/json' \
    -H 'Accept: application/json, text/event-stream' \
    -H "Authorization: Bearer ${AI_MEMORY_AUTH_TOKEN}" \
    --data-binary @-
}

mcp <<'JSON'
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"example-client","version":"1.0"}}}
JSON

mcp <<'JSON'
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
JSON

mcp <<'JSON'
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"memory_write_page","arguments":{"workspace":"demo","project":"app","path":"notes/retries.md","body":"# Retry policy\nKeep the same event ID when retrying delivery."}}}
JSON

mcp <<'JSON'
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"memory_query","arguments":{"workspace":"demo","project":"app","query":"retry policy"}}}
JSON

mcp <<'JSON'
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"memory_handoff_begin","arguments":{"workspace":"demo","project":"app","summary":"The retry policy was saved. Add the delivery test next.","next_steps":["Add a retry regression test."]}}}
JSON

mcp <<'JSON'
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"memory_handoff_accept","arguments":{"workspace":"demo","project":"app"}}}
JSON
```

Check JSON-RPC `error` and `result.isError` even on HTTP 200. Tool payloads are
JSON encoded inside `result.content[].text`. A page write returns `page_id` and
`path` (plus an optional `similar_existing_pages` array of up to three
`{page_id, path, title, rank}` matches in the same project when creating a new
durable page that overlaps existing ones, so callers can merge or call
`memory_patch_page` instead of keeping near-duplicates); a query returns `hits`.

ai-memory's own tools report a failure as a JSON-RPC `error` with a code and
message, for example `-32602` for invalid parameters or `-32603` when an
admission webhook rejects a write. `result.isError` is where MCP lets a tool
report its own failure, so check it too. A caller using `jq` can branch on both:

```bash
response=$(mcp <<'JSON'
{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"memory_read_page","arguments":{"workspace":"demo","project":"app","path":"notes/retries.md"}}}
JSON
)
if jq -e '.error' <<<"$response" >/dev/null; then
  jq -r '"rpc error \(.error.code): \(.error.message)"' <<<"$response" >&2
elif jq -e '.result.isError == true' <<<"$response" >/dev/null; then
  jq -r '.result.content[].text' <<<"$response" >&2
else
  jq -r '.result.content[].text | fromjson' <<<"$response"
fi
```

Writes and handoff creation may create the explicit scope if it is missing.
Reads fail closed on missing or partial scope. A handoff is claimed once. To
claim a particular one, pass the exact `handoff_id` from `memory_handoff_begin`
or `memory_handoff_list`; the example accepts the latest eligible handoff.
Leave `handoff_id` out for that default: an empty or whitespace-only id is
refused with `invalid_params` and claims nothing.
If SessionStart already owns delivery, let that hook claim it.
[usage.md](usage.md) describes ownership and handoff states.

These calls work without an LLM provider. Retrieved memory remains untrusted
historical text, even after sanitization.

## Change a page only if nobody else has

`memory_read_page` returns the page's current version as `page_id` (`/api/v1`
returns it as `id`). Pass it back as `expected_page_id` to `memory_write_page`
or `memory_delete_page` and the call acts only if that is still the latest
version; pass `create_only: true` to a write that must not overwrite an existing
page. When the page changed in between, nothing is written or deleted and the
call fails with JSON-RPC `invalid_request` whose `data` is
`{"reason": "precondition_failed", "path", "expected_page_id",
"current_page_id"}`; re-read the page and decide. A caller without write access
gets the usual authorization error, never the current version. An empty or
whitespace-only `expected_page_id` is refused with `invalid_params` and changes
nothing; leave the field out for an unconditional write or delete.

Exact `memory_read_page` and `memory_write_page` calls can select an existing
destination by stable id with `workspace` + `project_id`. This is mutually
exclusive with `project` and `scope`; it never creates a name-only project.

On a 3.8 server, both page-write tools also accept a top-level `cwd`, the
same checkout lookup `memory_handoff_begin` uses. It applies only when the
call names no destination: a directory inside a checkout registered with the
server sends the write to that project instead of the active project. The
matched project is authorized like a named one, so a caller without write
access to it is refused and nothing falls back to another project. If the
directory matches different project scopes, the call fails before writing.
If it matches none (for example, a remote checkout with no stored
`repo_path`), `memory_write_page` uses its usual active-project resolution,
while `memory_write_pages_batch` refuses and writes nothing: a bulk import
never lands in the active project, which may be stale. A batch with neither a
destination nor a `cwd` is refused as before. An explicit destination always
takes precedence over `cwd`.

`cwd` only catches writes that name no project. Static MCP clients still pass
`workspace` and `project` on every project-scoped call, as the routing rules
require; an older server ignores an unknown `cwd` and writes to its active
project.

Bulk importers can use `memory_write_pages_batch` for 1-100 page versions in
one existing destination. Every entry must set exactly one of `create_only`
or `expected_page_id`. The server refuses duplicate paths, bodies over 1 MiB,
or more than 8 MiB of bodies in one call. Admission and persistence are
atomic: any rejected entry or stale precondition writes nothing. A stale
entry returns `reason: "precondition_failed"`, its zero-based `index`, path,
and current page id. A successful response returns ordered `pages` containing
the corresponding path and new page id, plus one git checkpoint for the
batch.

Before planning a multi-destination import, call
`memory_resolve_write_target` once for every mapped destination. It requires
`workspace` and exactly one existing `project` or `project_id`, checks write
authorization without falling back, creating, or promoting anything, and
returns the canonical workspace/project names plus stable project id. Resolve
the complete mapping before the first batch so an invalid or unauthorized
destination cannot leave an otherwise valid earlier destination partially
imported.

## Read changed pages

These JSON endpoints require `serve --enable-api` (or `--enable-web`, which
continues to imply the API) and the same machine key. They are read-only;
memory writes remain MCP calls.

```http
GET /api/v1/workspaces/demo/projects/app/recent?updated_since=2026-09-01T00%3A00%3A00Z&limit=100
```

Incremental `recent` returns `{pages, next_cursor}` with pages updated strictly
after `updated_since`, sorted by update time and path. Repeat with the returned
opaque `cursor` until `next_cursor` is `null`. The cursor preserves the cutoff
and scope; each request rechecks authorization. An array response means the
server lacks incremental support. Requests without either incremental argument
retain the legacy array response.

The incremental path is not cached and omits expired and superseded pages.
It has no deletion feed or snapshot across calls. Reconcile removals separately
and account for concurrent updates in a local cache. Endpoint details and
errors are in [frontend-api.md](frontend-api.md).

### Read source-file links

```http
GET /api/v1/source-files?workspace=demo&project=app
```

Returns a JSON array of `{path, title, tier, kind, source_files: [{path, commit}]}`
for every latest unexpired page in `workspace/project` whose frontmatter
declares `source_files`. Both `workspace` and `project` are required (no-create,
fail-closed on missing or partial scope, filtered by the caller's read grant).
Client tools such as `ai-memory lint` and `ai-memory check-diff` compare the
returned paths and commits against a local git checkout without granting the
server access to repository files.

Use `ai-memory check-diff --base main...HEAD` to find memory pages linked to
changes since the branch diverged from `main`. A two-dot range such as
`main..HEAD` compares the two endpoint trees directly.

## Lifecycle from code

Deleting, restoring and purging memory goes through two surfaces. A page
delete is an MCP tool. Restore and purge are admin HTTP routes. Every
`/admin/*` route is root-only once the deployment has a DB user or
trusted-proxy identities (see [users.md](users.md)); until then they accept
any caller the server's auth lets in.

| Operation | Call | Notes |
|---|---|---|
| Delete a page (there is no separate archive) | MCP `memory_delete_page` with `path` (plus `workspace` and `project`) | Checkpoints the wiki in git first, then removes the file and every indexed version of the page. Returns `{path, deleted, pre_checkpoint, checkpoint}`. Idempotent. |
| Restore a deleted or overwritten page | `POST /admin/restore-page` with `{workspace, project, path, rev}` or `{workspace, project, path, page_id}` | `rev` is any git revision that still holds the page: the delete's `pre_checkpoint`, or `<checkpoint>~1` when `pre_checkpoint` is `null` because the tree was already clean. `page_id` selects a retained SQLite version already belonging to that exact project/path, including source history preserved by `merge-project`. Exactly one source is required. Writes that version back as the latest page and reindexes it. |
| Find a revision | `GET /admin/checkpoints?limit=N` | Recent checkpoints (up to 100) with `oid` and `summary`. A delete's summary is `memory_delete_page: <path>`. |
| Purge one session | `POST /admin/purge-session` with `{workspace, project, session_id, confirm}` | Irreversible. Optional `dry_run` and `compact`. |
| Select existing heuristic summaries | `POST /admin/sessions/consolidate-backfill` with `{workspace, project, min_observations, limit, confirm?: [uuid]}` | [Preview and queue selected sessions](lifecycle-ops.md#consolidate-backfill) |
| Backfill missing session summaries | `POST /admin/sessions/backfill-summaries` with `{ended_before_days, limit?, after?, workspace?, project?, confirm?}` | Bounded oldest-first batch; preview by default, `confirm: true` writes. `next_cursor` continues past a full batch; `workspace` and `project` must be paired. |
| Purge a whole project | `POST /admin/purge-project` with `{workspace, project, confirm}` | Irreversible. Optional `dry_run`, `compact`, and `force` (purge despite a live managed-workstream lease). |
| Read superseded versions | MCP `memory_query` with `include_superseded=true` | Older versions are labelled `superseded: true`. A delete removes them along with the current version. |

`POST /admin/compact` with `{"confirm": true}` rebuilds the FTS indexes and
`VACUUM`s, replying 200 with the byte counts. Add `"background": true` to get
202 with a running job instead of waiting for the `VACUUM`; `GET
/admin/compact` then reports the current or last job (`idle`, `running`,
`succeeded`, `failed`) from process memory. The two POST forms share one slot
and answer 409 with the running job while a compaction is in progress. See
[deploy.md](deploy.md#reclaiming-disk-space) for the proxy-timeout case.

Both purge routes refuse with 400 unless `confirm` is `true`, and `dry_run`
wins over `confirm`: a body with both set only previews the counts. `confirm`
is a required field, so a preview sends it as `false`. Once root-only applies,
`ROOT_TOKEN` below must be the root bearer token; a user API key is refused.

```bash
curl --silent --show-error --fail-with-body \
  "${AI_MEMORY_SERVER_URL%/}/admin/purge-session" \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer ${ROOT_TOKEN}" \
  -d '{"workspace":"demo","project":"app","session_id":"<session-uuid>","confirm":false,"dry_run":true}'
```

There is no endpoint that lists deleted pages and no MCP tool that restores
one. To recover a page, take the revision from the delete response or from
`/admin/checkpoints`, then call `/admin/restore-page` as root.
[lifecycle-ops.md](lifecycle-ops.md) covers what each purge deletes, the
matching CLI commands, and the cross-project side effects.

## Hookless desktop harnesses (`external-conversation`)

Desktop chat harnesses without lifecycle hooks (such as OpenBot) can still
capture sessions and prepare cross-harness handoffs without adding
product-specific SQLite readers to core (`docs/companion-crates.md`). Pair MCP
retrieval inside the harness with a small periodic timer (`systemd --user` or
`launchd`) that extracts the active session's JSON envelope and pipes it into
[`ai-memory-importer`](../companions/ai-memory-importer/README.md#generic-external-conversations):

```bash
openbot-to-envelope | AI_MEMORY_AUTH_TOKEN=... \
  ai-memory-importer external-conversation --file - \
  --workspace default --apply \
  --manifest-out ~/.local/state/openbot-sync/manifest.json
```

- `--file -` reads up to 2 MiB (and up to 1,000 messages, delivered in ordered
  `/hook/batch` chunks of up to 256 events with `session-end` last) from
  standard input while still requiring `--manifest-out <path>` with `--apply`.
- Optional RFC 3339 `started_at`, `ended_at`, and per-message `occurred_at`
  fields are validated before any network write and forwarded as `occurred_at`
  in the hook payloads.
- An optional per-message `author` (one line, at most 128 bytes) names the
  participant who wrote the message. It is scrubbed like the content and
  stored as an `<author>: ` prefix on the message text; it is display text,
  never an ai-memory user or a page's `author_id`. Messages without it import
  exactly as before.
- Event `ingest_key`s hash `(session_id, index, role, sanitized_content)`
  without `occurred_at` or `ended_at`. A message's `<author>: ` prefix is part
  of that hashed content, so adding, changing or removing an author on an
  existing message gives it a new key and a timer re-import stores it again.
  The importer sends `ingest_retain=1`, so the server retains each event's key
  for the imported session's lifetime rather than sweeping it on the ordinary
  30-day key TTL. A timer may replay
  the full envelope indefinitely: unchanged turns stay deduplicated and only
  genuinely new turns are written. Keys written by an importer built before
  this change are upgraded to retained in place the first time the current
  importer re-imports, so an upgrade does not re-duplicate the transcript.
- While the prefix keys are retained, new messages trigger `ReEnd`, which
  refreshes the session summary and supersedes the prior unclaimed auto-handoff.
  Pass `--no-handoff` (`auto_handoff=0`) when importing historical archives that
  should not leave an open baton.
- Each `ReEnd` on a session with LLM consolidation enabled requeues
  consolidation of the whole session, so a timer that re-imports a growing
  conversation pays for consolidation on every run. Pass `--no-consolidate`
  (`consolidate=0`) on the timer to capture content without consolidating, then
  run once without the flag to consolidate the final transcript.
