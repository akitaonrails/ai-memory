# Repository-level memory

Repository-level memory lets agents share Markdown notes across sessions by
storing them in an allowlisted GitHub repository. Each entry records its source
path, writer-supplied agent ID, timestamp, version, optional citation, and
optional expiration.

## Configure access

Set `AI_MEMORY_GITHUB_TOKEN` through the service's secret manager. Use a
fine-grained token with **Contents: read and write** permission, limited to
the repositories that the service needs to access. Do not put the token in
`config.toml` or commit it to a repository.

Add the same repositories to the allowlist:

```toml
[repo_memory]
allowed_repositories = ["org/repo"]
```

An empty allowlist leaves the integration disabled, so repository-memory tool
calls return a not-configured error. If the allowlist is configured but the
token is missing, the server reports a configuration error at startup.
Requests for repositories outside the allowlist are rejected before any
GitHub API call.

The GitHub token is one server-side service credential, not a per-agent OAuth
token. Every caller authorized to use this MCP server shares access to every
allowlisted repository; configure only repositories intended for that trust
group, and protect any non-loopback MCP listener with the server's normal
authentication and allowed-host controls. This integration does not use
`agent_id` as an authorization identity.

## MCP tools

The server exposes these tools:

| Tool | Purpose |
| --- | --- |
| `repo_memory_list` | List active, unexpired entries for an allowlisted repository. |
| `repo_memory_get` | Read the active entry associated with a source path. |
| `repo_memory_set` | Create or update an entry, incrementing its version. |
| `repo_memory_delete` | Delete an entry in a new Git commit; prior revisions remain in Git history. |

All repository-memory tools are available in the `full` profile. The compact
`core` profile intentionally omits them.

Each entry is stored as Markdown with YAML front matter under
`.ai-memory/repo-memory/`. The physical filename is a SHA-256 hash of the
source path; the front matter carries the repository and source path. Writes
use GitHub's Contents API and the repository's default branch. Updates include
the current file SHA; if another writer changed the file first, the MCP tool
returns a conflict and the caller must read and retry.

Expired entries are hidden from list/get results. The service checks configured
repositories hourly and marks expired entries with `status: expired`, retaining
their contents and history for audit.

## Examples

A Claude Code agent can use the configured MCP server to retrieve context
before editing a file:

```javascript
const result = await mcp.callTool("repo_memory_get", {
  repo: "org/repo",
  path: "docs/README.md"
});
```

After a successful pull request merge, a custom agent can record a decision
with a provenance link:

```javascript
await mcp.callTool("repo_memory_set", {
  repo: "org/repo",
  path: "docs/README.md",
  agent_id: "custom-agent",
  citation: "https://github.com/org/repo/pull/42",
  expires_at: null,
  content: "## Decision\n\nThe merged change establishes the new API contract."
});
```

Use an RFC 3339 timestamp for `expires_at` when an entry should expire. The
writer-supplied `agent_id` is provenance metadata, not an authenticated
identity claim.

## Validation

The repository-memory tests use a local mock GitHub API. They cover Markdown
front matter, create/update versioning, allowlist enforcement, conflict
handling, expiry filtering and marking, and deletion. They do not require a
personal GitHub token or a live test repository.
