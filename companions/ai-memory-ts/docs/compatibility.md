# Compatibility

## Server versions

| SDK | Minimum server | Newest tested server |
|---|---|---|
| 0.1.x | 3.0.0 | the server built from the same commit |

3.0.0 is the floor because it added conditional page writes and deletes
(`expected_page_id`, `create_only`) and the version id on page reads. An older
server would accept `expectedPageId` as an unknown argument and ignore it,
turning a guarded write into an unconditional one.

The SDK does not compare version strings. On the first wrapped call it reads
the server's `tools/list` and refuses any call whose tool or argument the
server does not list, with `UnsupportedServerError`. A development build
reports what it serves.

If `capabilities({ refresh: true })` opens a new session while a wrapped call
is waiting to send, the SDK checks that call against the new session's tool
list. If the old handshake or tool listing fails, calls still waiting to
send use the new session. This also applies to raw `callTool` requests
waiting for the handshake. The SDK never resends a call already in flight.

If the signal is already aborted or the timeout is invalid, `capabilities`
rejects the call before reading or clearing the cache. Other calls can
keep using the current session.

CI runs the integration suite, the schema drift test and every example against
the server built from the same commit, so the newest tested server is always
the current branch.

`GET /identity` and incremental `/api/v1/.../recent` shipped in 2.6.0, so they
are covered by the 3.0.0 floor.

Anchored page patches and section metadata shipped in 3.3.0. On older
supported servers, `pages.read` returns an empty `sections` list and
`sectionsTruncated: false`. `pages.patch` still requires the patch tool.

Page filters on `api.search` require server 3.7.0 or newer. Earlier servers
ignore them. For a literal `pathPrefix` with leading or trailing spaces use
3.7.6 or newer. The `api.searchExplain` route shipped in 3.8.0.

## MCP protocol versions

The client offers `2025-03-26` in `initialize` and accepts `2025-03-26` or
`2024-11-05` in the answer. It uses only `initialize`, `tools/list` and
`tools/call`, which behave the same in both. Stateless mode (the server
default) and stateful mode (`--http-stateful`) are both supported.

## Runtimes

| Runtime | Status |
|---|---|
| Node 22 | supported, tested in CI |
| Node 24 | supported, tested in CI |
| Bun, Deno | not tested in CI; the SDK uses only `fetch`, `AbortSignal`, `TextDecoder` and `URL`. A manual smoke run (write, conditional write, `update`, query, `api.recent`, handoff, admin dry run, transport error) passed on Bun 1.4.3 and Deno 2.9.6 |
| Browsers | not supported: keep tokens on a server |

On a runtime without a global `fetch`, pass one with the `fetch` option.

## Versioning

The SDK versions independently of the server and stays below 1.0.0 until a
caller outside this repository ships on it. During 0.x, a minor release may
add methods or raise the minimum server version; a patch release only fixes
bugs. See [CHANGELOG.md](../CHANGELOG.md).
