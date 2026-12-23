# Design: first-party Hermes memory-provider plugin

Status: accepted, implementation in progress. Tracks #2183 (follow-up to #172).

## Problem

Hermes is listed as a supported harness, but the integration ai-memory
generates assumes the `ai-memory` binary sits next to Hermes: the generated
hooks shell out to it once per lifecycle event, and the generated MCP entry
runs `ai-memory mcp-bridge` over stdio. When Hermes runs in its official
`nousresearch/hermes-agent` container and ai-memory runs as its own container,
the binary is not in the Hermes image. An operator then has to bake a custom
Hermes image with the binary copied in (rebuilt for every Hermes and ai-memory
release) or download the right architecture into the data volume and point each
hook at an absolute path. Nothing installs or updates the binary, upgrading the
server repeats the manual step, and a binary/server version skew has no stated
safety guarantee. Each hook event also starts a fresh process (six entries, a
20-second timeout each).

Hermes has a memory-provider plugin API that needs only HTTP: a server URL, a
token, and an HTTP client. A community plugin by @MrLuciano already uses it
(`MrLuciano/ai-memory-hermes-plugin`). This design ships a first-party plugin
that talks to a remote ai-memory server over its public HTTP and MCP surfaces,
so a containerized Hermes needs no ai-memory binary and no custom image.

## Boundary: this is a companion, not core

Per [`companion-crates.md`](companion-crates.md), ai-memory stays a memory
substrate and companions integrate through public HTTP/MCP surfaces rather than
patching core. The plugin is a companion:

- it lives in `companions/ai-memory-hermes/`, is not a workspace member, and
  ships nothing into the server binary or its Docker image;
- it is written in Python because Hermes's plugin ecosystem is Python
  (`agent.memory_provider.MemoryProvider`, `pyproject.toml` dependency
  resolution), matching the rule that another language appears only where its
  target ecosystem requires it (the TypeScript SDK and the Swift app are the
  precedents);
- it reaches the server only through documented public endpoints: `/hook` for
  lifecycle capture, the MCP-over-HTTP tool endpoint for recall, deliberate
  writes and the session brief. It never assumes a co-located binary.

Hermes's own developer guide states that bundled first-party providers (those
under Hermes's `plugins/memory/`) are closed to new additions, so the plugin is
distributed from this repository and installed into Hermes as a user/package
plugin, not upstreamed into Hermes.

## Licensing: clean-room, with credit

The issue suggests adopting the community plugin directly. We do not copy it:
its author has not agreed to relicensing and its license has not been cleared
for inclusion here. The first-party plugin is written clean-room against two
things we control or that are publicly documented: Hermes's published
`MemoryProvider` API and ai-memory's own public HTTP/MCP contract. It credits
the community plugin as prior art in its README. If its author (`MrLuciano`)
later wants to contribute their implementation under this repository's license,
that is a separate, welcome path that supersedes this one.

## Hermes provider API → ai-memory surface

Hermes invokes these `MemoryProvider` hooks (from its developer guide). The
plugin maps each onto a public ai-memory surface:

| Hermes hook | When | ai-memory surface |
|---|---|---|
| `is_available()` | agent init, no network | local config check only (URL present) |
| `initialize(session_id, **kwargs)` | once at startup | resolve the project from config, marker, git remote or `cwd`, as the native hooks do; after the session-start capture, read from the project the server stores it in (`GET /scope`, #3144); report history left under an older name (`GET /api/v1/projects`, `GET .../sessions`) |
| `system_prompt_block()` | system-prompt assembly | `GET /api/v1/workspaces/{ws}/projects/{p}/briefing` |
| `prefetch(query, *, session_id)` | before each turn (recall) | `GET /api/v1/search`, or `POST` for a long prompt (ranks like `memory_query`); bounded to Hermes's spill ceiling |
| `queue_prefetch(query, ...)` | after a turn, pre-warm, on Hermes's background worker | same search path, best-effort |
| `sync_turn(user, assistant, *, session_id, messages)` | after each turn, on Hermes's background worker | `POST /hook/batch` lifecycle observation(s) for the turn, under the turn's own `session_id` |
| `on_session_switch(new_session_id, ...)` | Hermes starts or resumes another session | none; later captures without a `session_id` use the new id |
| `get_tool_schemas()` | provider registration | none; the plugin adds no tools (`[]`) |
| `on_session_end(messages)` | conversation end | `POST /hook/batch` session-end event (flush) |
| `on_memory_write(action, target, content, metadata)` | built-in memory write | optional mirror via MCP `memory_write_page` (phase 4) |
| `shutdown()` | process exit | drain any in-flight capture |

Reads go through the public read-only `/api/v1` REST surface: `search` ranks
like `memory_query`, and `briefing` returns the SessionStart brief and any open
handoff. Both are plain JSON over `httpx`, which matches the "only needs HTTP"
premise and avoids the MCP streamable-HTTP handshake a reader does not need.
Capture (`sync_turn`, `on_session_end`) goes through `/hook/batch`, the server's
only sanitized ingestion path, carrying producer provenance and stable retry
IDs per the [external lifecycle contract](external-lifecycle.md) so re-sent
events dedupe. There is no native ai-memory capture running inside Hermes to
suppress; the plugin is the sole producer. Mirroring Hermes's own built-in
memory writes (`on_memory_write`) is a deliberate write, which the read-only
`/api/v1` surface does not cover, so it is a later phase over the MCP tool
endpoint or `/admin/write-page` and is off by default; the core plugin needs
only a token-bearing HTTP client.

Hermes dispatches `sync_turn` and `queue_prefetch` on its serialized
background worker. Both hooks finish their HTTP call there so the manager
can preserve write order, carry the profile context and wait for queued
writes during shutdown. A separate provider thread would outlive that wait.

All paths derive from `kwargs["hermes_home"]` and
`register()` returns a fresh instance, with no module/class-level state.

## Configuration and setup

`get_config_schema()` declares the fields `hermes memory setup` prompts for:

- `server_url` (required, `url`), for example `http://ai-memory:49374`;
- `token` (`secret: true`, written to `.env` as `AI_MEMORY_AUTH_TOKEN`): the
  server bearer, optional for a loopback/anonymous server;
- `workspace` / `project` (optional): an explicit scope override; otherwise the
  plugin resolves scope from the Hermes `cwd` like any other client. It ports
  the marker walk, home routes and remote naming (`ai_memory_hermes/scope.py`)
  and sends the server the same routing fields a native hook sends. Remotes are
  read with `git remote -v`, bounded to two seconds, without a shell and without
  inherited `GIT_*` variables. The server can still store a capture in a
  project the plugin cannot predict: the one that already holds the
  repository's identity (an explicit `identity`, or `identity_style =
  "host_path"`), or the one opened at the repository root above a
  subdirectory. So after its session-start capture the plugin asks
  `GET /scope` with the same routing fields and reads from the project the
  server names. A `404` (nothing stored there yet, or a server older than the
  route) or any other failure keeps the local guess, logged once per process
  (#3144).

`save_config()` writes the non-secret fields; the token stays in Hermes's
`.env`. No ai-memory binary, config file, or data directory is required on the
Hermes side.

## Version-skew safety

The public `/hook` and MCP contracts are versioned and backward-compatible
across server upgrades, which is exactly what the co-located-binary approach
could not promise. The plugin pins no server version; it degrades gracefully if
an optional surface is missing (a recall failure returns empty context rather
than breaking the turn, and a capture failure is logged and dropped, never
raised into Hermes's turn loop).

## Packaging and install

```
companions/ai-memory-hermes/
  ai_memory_hermes/  # MemoryProvider, HTTP client, scope resolution, register(ctx)
  plugin.yaml        # name, version, description, hooks, python_dependencies
  pyproject.toml     # entry point hermes_agent.memory_providers, httpx dep
  README.md          # usage, release steps, credit to the community plugin
  tests/
```

The distribution is `ai-memory-hermes` on PyPI, available once the first release
is published. Install it into the Python environment that runs Hermes, then run
`hermes memory setup`:

```
python -m pip install ai-memory-hermes
```

Until then, `python -m pip install ./companions/ai-memory-hermes` installs it
from the source tree. Hermes finds it through the
`hermes_agent.memory_providers` entry point. Only HTTP reaches out from the
Hermes container to the ai-memory container.

The plugin is versioned and released on its own.
`.github/workflows/hermes-publish.yml` runs only by manual dispatch from `main`.
A build job without an OIDC token lints, tests, builds and checks the packages;
a second job, behind the `pypi` environment's required reviewer, exchanges its
OIDC token for a short-lived PyPI credential and uploads that artifact. The
steps are in the [README](../companions/ai-memory-hermes/README.md#release-maintainers).

## Testing

- Unit: each hook maps to the right request against a stub HTTP server
  (recall → `GET /api/v1/search`, brief → `GET .../briefing`, `sync_turn` →
  `POST /hook/batch`), including the failure-is-dropped contract. Reuse Hermes's `MemoryManager` test harness
  (`add_provider`/`initialize_all`/`sync_all`/`on_session_end`) where available.
- Integration: run the plugin against a real local ai-memory server (as the TS
  SDK's integration tests do), asserting a captured turn becomes an observation
  and a follow-up `prefetch` recalls it.
- The companion runs its own gate (`ruff`/`pytest` equivalent) separately from
  the Rust workspace; nothing in the core workspace depends on it.

## Phased implementation

1. Scaffold `companions/ai-memory-hermes/` with the provider skeleton,
   `plugin.yaml`, `pyproject.toml`, config schema, README (with credit), and a
   thin HTTP client wrapping the bearer token.
2. Recall + brief: `prefetch`/`queue_prefetch`/`system_prompt_block` over
   `GET /api/v1/search` and `GET .../briefing`, with the spill ceiling and
   context-thread handling.
3. Capture: `sync_turn`/`on_session_end` over `POST /hook/batch` with producer
   provenance and stable retry IDs; failures logged, never raised.
4. Write mirror (optional, off by default): `on_memory_write` →
   `memory_write_page`/delete over the MCP tool endpoint or `/admin/write-page`.
5. Docs: a cookbook entry and the support-matrix note that Hermes-in-Docker no
   longer needs the binary; keep the hook/MCP recipe documented for the
   binary-co-located case.

## Alternatives considered

- Keep the community plugin third-party (the #172 outcome): leaves every user
  to vet and track an external repo.
- Document a custom-image / bind-mount recipe for the binary: works but stays
  manual and must be re-done on every upgrade.
- Upstream a bundled provider into Hermes: Hermes core is closed to new bundled
  providers.
