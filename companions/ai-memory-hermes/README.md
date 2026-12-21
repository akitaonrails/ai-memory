# ai-memory-hermes

A first-party [Hermes](https://github.com/NousResearch/hermes-agent) memory
provider that stores a Hermes session's memory in a remote
[ai-memory](https://aimemory.sh) server over HTTP.

Hermes runs the plugin; ai-memory runs anywhere the plugin can reach over the
network. A containerized Hermes needs no co-located ai-memory binary. The plugin
speaks only ai-memory's public surfaces (`httpx` is its one dependency):

- recall and the session brief over the read-only `/api/v1` REST API;
- turn and lifecycle capture over `POST /hook`.

See `docs/design-hermes-memory-provider-plugin.md` in the ai-memory repository
for the full design, the hook-to-endpoint mapping, and the version-skew contract.

## Install

In the Python environment that runs Hermes, install the plugin from the root
of the [ai-memory source tree](https://github.com/akitaonrails/ai-memory).

```bash
python -m pip install ./companions/ai-memory-hermes
```

Hermes discovers the provider through the `hermes_agent.memory_providers` entry
point. Or drop this directory into Hermes's plugin path; `plugin.yaml` and the
package `register` entry point both work.

## Configure

Run Hermes's memory setup and choose `ai-memory`, or set the environment
directly (Hermes keeps secrets in its `.env`):

| Variable | Required | Meaning |
| --- | --- | --- |
| `AI_MEMORY_SERVER_URL` | yes | Server URL, e.g. `http://ai-memory:49374` |
| `AI_MEMORY_AUTH_TOKEN` | no | Bearer token; omit for a loopback server with no auth |
| `AI_MEMORY_WORKSPACE` | no | Workspace name (defaults to `default`) |
| `AI_MEMORY_PROJECT` | no | Project name (defaults to the session directory name) |

The server's own fallbacks apply when workspace or project is unset: the
`default` workspace and the session directory's basename as the project, the
same scoping a native hook resolves.

## What it captures

The provider captures each turn's user prompt and the session lifecycle, the
same shape ai-memory records for a natively hooked session. Assistant text is
reconstructed by the server's consolidation from the captured prompts rather
than sent as its own event. When Hermes switches sessions, queued prompts
keep their original session ID. Recall surfaces consolidated memory, so a
just-captured turn becomes searchable after the next consolidation pass, not
instantly.

## Prior art

A community Hermes memory plugin for ai-memory by MrLuciano demonstrated the
integration first. This first-party plugin is an independent, clean-room
implementation built against ai-memory's documented HTTP surfaces; it does not
copy that plugin's code. Credit to that earlier work for showing the fit.

## Development

```bash
pip install -e '.[dev]'
ruff check .
pytest                     # unit tests (stub HTTP server)
AI_MEMORY_BIN=/path/to/ai-memory pytest -m integration   # against a real server
```

The unit tests need no ai-memory binary. The integration test starts a real
server when `AI_MEMORY_BIN` points at one and is skipped otherwise.

## License

MIT, matching Hermes.
