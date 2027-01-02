# ai-memory-hermes

A first-party [Hermes](https://github.com/NousResearch/hermes-agent) memory
provider that stores a Hermes session's memory in a remote
[ai-memory](https://aimemory.sh) server over HTTP.

Hermes runs the plugin; ai-memory runs anywhere the plugin can reach over the
network. A containerized Hermes needs no co-located ai-memory binary. The plugin
speaks only ai-memory's public surfaces (`httpx` is its one dependency):

- recall and the session brief over the read-only `/api/v1` REST API;
- turn and lifecycle capture over `POST /hook`;
- the project those captures are stored in over the read-only `GET /scope`.

The [design note](https://github.com/akitaonrails/ai-memory/blob/main/docs/design-hermes-memory-provider-plugin.md)
has the hook-to-endpoint mapping and the version-skew contract.

## Install

Install the plugin in the Python environment that runs Hermes. Once
[`ai-memory-hermes`](https://pypi.org/project/ai-memory-hermes/) is published on
PyPI:

```bash
python -m pip install ai-memory-hermes
```

Until then, or to run a change that is not released, install it from the root of
the [ai-memory source tree](https://github.com/akitaonrails/ai-memory):

```bash
python -m pip install ./companions/ai-memory-hermes
```

Hermes finds the provider through the `hermes_agent.memory_providers` entry
point. Use either this plugin or the lifecycle hooks `ai-memory install-hooks
--agent hermes` generates: with both, each prompt is captured twice.

## Configure

Run Hermes's memory setup and choose `ai-memory`, or set the environment
directly (Hermes keeps secrets in its `.env`):

| Variable | Required | Meaning |
| --- | --- | --- |
| `AI_MEMORY_SERVER_URL` | yes | Server URL, e.g. `http://ai-memory:49374` |
| `AI_MEMORY_AUTH_TOKEN` | no | Bearer token; omit for a loopback server with no auth |
| `AI_MEMORY_WORKSPACE` | no | Workspace name, when the directory should not decide it |
| `AI_MEMORY_PROJECT` | no | Project name, when the directory should not decide it |

### Which project a session uses

Leave the last two unset and the plugin picks the project the way ai-memory's
own hooks do, so Hermes shares memory with the other agents working in the same
checkout. The first match wins:

1. `project` in the nearest `.ai-memory.toml`, or a matching route in
   `~/.ai-memory.toml`;
2. the git remote (`upstream`, then `origin`): `github.com/acme/api` is project
   `acme-api`, in every clone and worktree;
3. the folder name.

The server and plugin skip the remote if its normalized identity, after trimming,
exceeds 512 bytes or contains whitespace, control characters or an empty path segment.

Like the native hooks, home routes ignore ASCII case on Windows drive and
UNC paths. For example, `C:/Work/Équipe` matches `c:/work/Équipe/src` and
leaves `c:/work/équipe/src` to its own route.

The workspace is the marker's, else `default`.

The server has the last word on where a capture is stored. A second checkout
that declares the same `identity`, or that uses `identity_style = "host_path"`,
joins the project the first checkout created, under that checkout's folder
name. A session in a subdirectory of a repository joins the project opened at
the repository root. After registering the session, the plugin asks the server
(`GET /scope`) where it stores it, and recalls and briefs from that project.
When the server cannot say, because nothing is stored there yet or it predates
the route (ai-memory 3.8 and earlier), the plugin logs it once and keeps the
project it resolved itself. See
[the marker file](https://github.com/akitaonrails/ai-memory/blob/main/docs/marker-file.md)
for every key. Two cases to know about:

- Reading the remote needs `git` on the `PATH` of the process that runs Hermes.
  In a container without it, or where git refuses a bind-mounted checkout owned
  by another user, the plugin logs a warning and uses the folder name. Install
  git there, or name the project in `.ai-memory.toml`.
- A marker with `server = "..."` sends its repository to another ai-memory
  server. The plugin knows only `AI_MEMORY_SERVER_URL`, so it stores and recalls
  nothing for that session and logs why. An invalid route map in
  `~/.ai-memory.toml` stops it the same way.

A Hermes session without a directory of its own, such as a messaging chat, uses
`TERMINAL_CWD` when that names an existing directory, else the directory Hermes
runs in. Inside a gateway, `TERMINAL_CWD` counts only for the `default` profile;
another profile can carry an `.ai-memory.toml` in its own Hermes home.

### Upgrading from an earlier source checkout

Builds installed from the source tree before the first PyPI release named the
project after the folder, in workspace `default`. In most cases there is nothing
to do: the first new session makes the server rename that project in place, with
its history. For a Git remote in the same workspace, the plugin suggests a
merge into the repository's name only when the server lists two distinct
projects. If the server is still processing the first capture, the plugin
checks again at the next session start.

When it cannot, because a marker names another project or workspace, or both
names already exist, the plugin logs a warning at session start with the
commands for that directory. It never moves data itself. They look like this:

```bash
ai-memory merge-project --workspace default --from-project-id <id> --into acme-api --confirm
```

For a name starting with a dash, keep the `=` in the printed command.
For example, `--into=-shared` passes the project name `-shared` as one
option value.

If the history crosses workspaces and the destination already has a project
with the old name, the notice suggests a temporary rename before the move.
This also applies when the old name is a Git alias. For example, moving
`default/api` to `team/platform` can require a rename if `team/other-api`
already answers to `api`. The project list omits aliases, so when the
destination has projects and the name looks free, the plugin checks it
with one session-list request limited to one row.

Leave out `--confirm` to preview the merge. It keeps sessions, observations and
page history, and it moves everything in the old project, so check the preview
if other work shared that name. The server refuses while the old project has
open sessions: end them in Hermes, or see `ai-memory finalize-session --help`.
If `move-project` answers that it is the active session's project, run it again
with `--force` once no session is using it. To stay on the old project instead,
set `AI_MEMORY_WORKSPACE` and `AI_MEMORY_PROJECT` to its names.

## What it captures

The provider sends one `POST /hook` for session start, each nonblank user
prompt and session end. It omits the assistant's reply. When Hermes switches
sessions, queued prompts keep their original session ID. The new session
records the same working directory even when `AI_MEMORY_PROJECT` sets the
project explicitly. When Hermes passes `agent_context`, only primary sessions
are captured: cron, subagents and flush contexts do not create or write memory
sessions. Older Hermes versions that omit this field retain the normal capture
behavior. Read-only project-scoped recall remains available to the provider
when the host invokes it.

Delivery is best effort. The server returns `202 Accepted` before it stores
the event. The plugin logs failed requests and drops them without retrying.
Replaying a turn after a timeout can record the same prompt twice.

Recall surfaces consolidated memory. A new turn becomes searchable after the
next consolidation pass.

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

The unit tests need git but no ai-memory binary. They read the project-naming
cases the other clients share, in `crates/ai-memory-core/fixtures/`. The
integration tests start a real server when `AI_MEMORY_BIN` points at one, compare
the project the plugin picks with the native hook's, and are skipped otherwise.

## Release (maintainers)

The plugin has its own version and its own release, separate from the server's.
`.github/workflows/hermes-publish.yml` builds it and uploads it to PyPI with
trusted publishing, so no PyPI token is stored anywhere.

Once, before the first upload:

1. On GitHub, create the environment `pypi` (Settings, Environments). Add a
   required reviewer, and under "Deployment branches and tags" allow only `main`.
2. On PyPI, add a pending publisher (Account settings, Publishing) with project
   `ai-memory-hermes`, owner `akitaonrails`, repository `ai-memory`, workflow
   `hermes-publish.yml` and environment `pypi`. A pending publisher does not
   reserve the name; the first upload does.

For each release:

1. Set the new version in `pyproject.toml` and `plugin.yaml`, run `uv lock`, and
   merge that to `main`.
2. Dispatch the workflow from `main` with that version:
   `gh workflow run hermes-publish.yml --ref main -f version=X.Y.Z`.
3. Read the build job's log, which lists the contents of both packages, then
   approve the `pypi` deployment.

The workflow refuses another branch, a version that differs from
`pyproject.toml`, and a version already on PyPI. PyPI never accepts the same
version twice: after a bad release, yank it there and publish a new one.

## License

MIT. See [LICENSE](https://github.com/akitaonrails/ai-memory/blob/main/LICENSE).
