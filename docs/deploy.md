# Deploying ai-memory to a homelab

This guide follows the pattern documented in `bin/deploy`. You end up
with a long-lived ai-memory container on your homelab host,
reachable on your LAN at `http://<host>:49374/mcp`, configured with
your LLM/embedding API keys, with backups handled by whatever you
already use for `/var/opt/docker/...`.

If you want a native Linux service instead of Docker, use the Arch/AUR
systemd path in [`docs/install.md`](install.md#arch-linux-native-packages-aur).
That install mode uses `/var/lib/ai-memory` plus `/etc/ai-memory/` for the
system service, or XDG user paths for the user service. The Docker deployment
below remains `/data` inside the container and `/var/opt/docker/...` on the
host.

Published Docker images include `linux/amd64` and `linux/arm64` manifests, so
homelab hosts on x86_64 and ARM64 can pull the same tag natively.

## What gets committed vs. what stays local

The repo ships **templates only**. The real files with your homelab
specifics and API keys live next to them with the `.example` suffix
stripped, and are gitignored.

| Committed (template) | Live (gitignored) | What it holds |
|---|---|---|
| `bin/deploy` | (the script itself; safe to commit) | The build/push/restart logic |
| `bin/deploy.env.example` | `bin/deploy.env` | `SERVER`, `DEPLOY_DIR`, `IMAGE` |
| `docker/docker-compose.prod.yml.example` | `docker/docker-compose.prod.yml` | Image tag, port mapping, volume path |
| `docker/.env.production.example` | `docker/.env.production` | LLM + embedding API keys |

`.gitignore` excludes the live files. If you ever see one staged,
something has drifted; unstage it before committing.

## First-time setup (one-time)

```bash
# 1. Stamp your homelab values into the local config.
cp bin/deploy.env.example bin/deploy.env
$EDITOR bin/deploy.env                # fill SERVER / DEPLOY_DIR / IMAGE

cp docker/docker-compose.prod.yml.example docker/docker-compose.prod.yml
$EDITOR docker/docker-compose.prod.yml   # set the image tag + adjust ports if needed
                                         # (it pins the current release; for bin/deploy
                                         # use the same tag as IMAGE, e.g. :homelab)

cp docker/.env.production.example docker/.env.production
$EDITOR docker/.env.production        # fill credentials; pick an LLM provider (model override optional)

# 2. Create the deploy dir on the homelab. Source bin/deploy.env so
#    SERVER/DEPLOY_DIR are exported in this shell.
source bin/deploy.env
ssh "$SERVER" "sudo mkdir -p $DEPLOY_DIR/data && \
               sudo chown -R 1000:1000 $DEPLOY_DIR"

# 3. Copy the compose + env to the homelab.
scp docker/docker-compose.prod.yml "$SERVER:$DEPLOY_DIR/docker-compose.yml"
scp docker/.env.production         "$SERVER:$DEPLOY_DIR/.env.production"

# 4. Run the first deploy.
bin/deploy
```

After step 4, the container should be running. Verify:

```bash
curl http://<homelab>:49374/mcp
# Expect a JSON-RPC error (which means the port is reachable and the
# server is responding). "Connection refused" means the container
# isn't up or the port mapping is wrong.

ssh "$SERVER" "docker inspect --format='{{.State.Health.Status}}' ai-memory"
# Expect: healthy
```

## TrueNAS SCALE and other NAS hosts

There is no TrueNAS catalog app, but the published image runs as a custom app
on any NAS that runs Docker containers. TrueNAS SCALE 24.10 and later can
install one from a Compose file. What the image expects:

- the image `docker.io/akitaonrails/ai-memory:<version>` (pin a version rather
  than `latest`, so an update is a deliberate change of tag);
- a persistent dataset mounted at `/data`, owned by uid and gid **1000**, the
  image's `ai-memory` user. TrueNAS apps default to uid 568, so either give
  the dataset to 1000 or run the container as the dataset's owner;
- port `49374` published to the LAN;
- a bearer token and an allowed-hosts list, because the server is reachable
  from the network (see the next section).

```yaml
services:
  ai-memory:
    image: docker.io/akitaonrails/ai-memory:<version>
    restart: unless-stopped
    ports:
      - "49374:49374"
    volumes:
      - /mnt/<pool>/apps/ai-memory:/data
    environment:
      AI_MEMORY_AUTH_TOKEN: "<64 hex chars from `ai-memory generate-auth-token`>"
      # Every name or address clients use to reach the NAS.
      AI_MEMORY_ALLOWED_HOSTS: "truenas.local,192.0.2.10,localhost,127.0.0.1"
```

The image's healthcheck runs `ai-memory healthcheck --timeout-ms 3000`. By
default it takes the host and port from `AI_MEMORY_BIND` and the normalized
base path from `AI_MEMORY_BASE_PATH`, then requests
`http://<host>:<port><base-path>/healthz`. Wildcard binds map to loopback
(`0.0.0.0` to `127.0.0.1`, `[::]` to `[::1]`); an IP literal or `localhost`
keeps its host, so `bind = "[::1]:49374"` is probed on `::1`. Any other host
name is rejected before resolution with an explicit error. `localhost` may use
the system resolver. Use `--url <base-url>` for an explicit probe of a hostname
binding, or set `bind` to an IP literal or a wildcard address.
It ignores `AI_MEMORY_SERVER_URL` and environment proxies, does not resolve or
send authentication, and does not create log files. If `serve` receives a
command-line-only `--bind` or `--base-path` override, set the corresponding
environment variable too so the separate probe process sees the same target.
The timeout starts after configuration loading and covers the local request.

For an explicitly remote probe, run `ai-memory healthcheck --url <base-url>`
with an `http://` or `https://` base URL carrying a host and no embedded
credentials. This mode uses normal client proxy settings, while keeping the
probe unauthenticated: neither mode resolves or sends bearer/OIDC credentials
or touches `auth.json`. Both modes require a positive `--timeout-ms`, run on
the single-threaded runtime before file logging starts, accept only 2xx, and
never follow redirects. All four Compose templates inherit the selected image's
`HEALTHCHECK` instead of overriding it, so an older pinned image keeps its own
working probe. Point clients at `http://<nas>:49374` with the same token, as
described below for any LAN server. Backups of the dataset follow
[Backups](#backups): take `ai-memory backup` snapshots, not a copy of a live
SQLite file.

## Security - bearer-token auth + encrypted transport

The default `docker-compose.prod.yml.example` binds to `0.0.0.0:49374`
so the LAN can reach the MCP endpoint. **A LAN-bound server with no
auth lets anyone on the network call destructive MCP tools** (delete
all pages, inject fake observations, drain your LLM budget). ai-memory
ships a built-in bearer-token check; turn it on before the first deploy.

```bash
# 1. Generate a token (32 bytes / 64 hex chars).
ai-memory generate-auth-token >> docker/.env.production
$EDITOR docker/.env.production    # prefix the new line with AI_MEMORY_AUTH_TOKEN=

# 2. Sync to the homelab + restart.
scp docker/.env.production "$SERVER:$DEPLOY_DIR/.env.production"
ssh "$SERVER" "cd $DEPLOY_DIR && docker compose up -d"
```

The startup log will now show `auth=true`. Verify from the laptop:

```bash
curl -sI http://homelab:49374/handoff             # → HTTP/1.1 401 Unauthorized
curl -sI http://homelab:49374/handoff \
     -H "Authorization: Bearer $TOKEN"            # → HTTP/1.1 200 OK
```

**Then update every MCP client** to send the same token. `ai-memory
install-mcp --client <name> --auth-token <token>` prints the exact
snippet for every client in the [README Support Matrix](../README.md#support-matrix);
run `ai-memory install-mcp --help` for the current accepted values. The agent
CLI sends an `Authorization: Bearer <token>` header on every call; ai-memory's
middleware validates with a constant-time comparison. For Claude Code, prefer
the session-aware bridge: `ai-memory install-mcp --client claude-code
--session-aware --apply --auth-token <token>` keeps the token in
`<data_dir>/auth-token` instead of `~/.claude.json`, and after
`install-hooks --apply --auth-token <token>` the same command works without
`--auth-token`, since the bridge reads the key the hooks hold.

**Encrypted transport.** Plain HTTP on the LAN means anyone with a
packet capture can read the bearer token (and native `aim_` keys once
multi-user mode is on) in transit. Add a TLS-terminating reverse
proxy in front of ai-memory (Caddy with Let's Encrypt, Caddy with
its internal CA, Cloudflare Tunnel, nginx, or external cert files)
when you bind beyond loopback or turn on multi-user.

**See [`docs/https-via-proxy.md`](https-via-proxy.md)** for the full
deployment guide, including:

- When to add TLS and when to skip it (the loopback + stdio cases don't need it).
- Copy-paste docker compose templates in [`docker/compose.tls.caddy.yml`](../docker/compose.tls.caddy.yml) and [`docker/compose.tls.cloudflared.yml`](../docker/compose.tls.cloudflared.yml).
- Per-OS trust-store install for the internal-CA path (the load-bearing manual step).
- [Hosting under a subpath](https-via-proxy.md#hosting-under-a-subpath) via `--base-path` / `AI_MEMORY_BASE_PATH` when ai-memory shares a hostname with other apps.
- The "what can go wrong" sections, so you don't ship security theatre by accident.

For the single-user-on-loopback Quick Start, the bearer token alone
remains acceptable: the token stops the LAN neighbour, and loopback
stops the packet capture. Add TLS once the deployment is no longer
"single user, single machine."

## Routine deploys

After the first-time setup, every later deploy is:

```bash
bin/deploy
```

It builds the image locally, pushes to your registry, pulls on the
homelab, and restarts. The compose file + env file on the homelab are
unchanged between deploys; if you ever need to change them, scp the
new copy + re-run `bin/deploy`.

The restart step stops the running container with SIGTERM. The image uses
`tini` as PID 1 to forward SIGTERM and SIGINT to the server and reap orphaned
helper processes. The server handles those signals on both transports and
bounds each wait in its shutdown path at five seconds, so a restart (or a
plain `docker stop` or `docker compose down`) drains and exits in a few
seconds instead of waiting out the supervisor's grace period and ending in
SIGKILL. Under the native systemd unit the server handles the same signals,
so `systemctl stop` drains instead of cutting off the durable SessionEnd
consolidation worker. The five-second bound is fixed and not configurable.
`docker kill` remains the way to stop the server without waiting for the
drain. No additional `docker run --init` is needed for the published image.

## The runtime image

The published image is distroless (#3124). Its base is
`gcr.io/distroless/cc-debian12:nonroot`, pinned by digest and refreshed by
Dependabot. That base holds glibc, libgcc, OpenSSL, CA certificates and tzdata,
and nothing else: no shell, no coreutils, no `apt`, no `perl-base`. Debian slim
images must carry those required packages, and most of the CVEs that image
scanners reported against the old `debian:bookworm-slim` runtime came from
them, with no fix available on any slim base.

On top of the base the image adds:

- `/usr/local/bin/ai-memory`, the same binary as the Linux release tarball;
- `tini` as PID 1 (`ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/ai-memory"]`,
  as before) to forward signals and reap orphaned helper processes. The server
  starts child processes in a few places (an `[auto_improve]` eval command,
  CLI-backed LLM providers, the git CLI fallback when one is installed), and
  without an init their orphans would collect as zombies;
- `libz.so.1` from Debian's `zlib1g`, which the release binaries link and the
  `cc` base lacks;
- dpkg records for `tini` and `zlib1g` in the `/var/lib/dpkg/status.d/` layout
  distroless uses, so scanners still list both packages and their CVEs;
- the `ai-memory` user, UID and GID 1000 with home `/data`, and an empty
  `/data` owned by it. The server runs as that user, as it always has;
- the bundled lifecycle hooks under `/usr/local/share/ai-memory/hooks`.

The release binaries are built on Ubuntu 22.04 (glibc 2.35) and need nothing
newer than the base's glibc 2.36. Images built from source compile on
`rust:1.95-slim-bookworm`, the same Debian release.

The image's `HEALTHCHECK` already runs the binary (`ai-memory healthcheck`),
so it works unchanged. What no longer works is anything that needs a program
the image does not have:

- **A Compose healthcheck with a shell, `curl` or `wget`** (`test: ["CMD-SHELL", ...]`,
  `curl -f http://localhost:49374/healthz`). Delete it and inherit the image's
  own, or call the binary:
  `test: ["CMD", "/usr/local/bin/ai-memory", "healthcheck", "--timeout-ms", "3000"]`.
- **A custom `entrypoint` or `command` wrapped in `sh -c`.** Pass the
  arguments to `ai-memory` directly; Compose `environment:` covers what a
  wrapper script used to export.
- **`docker exec -it ai-memory sh`, or `docker exec` with `ls` or `cat`.**
  `docker exec ai-memory ai-memory <subcommand>` works as before.
  To look at files, copy them out (`docker cp ai-memory:/data/wiki ./wiki`), or
  attach a throwaway shell to the same volumes:
  `docker run --rm -it --volumes-from ai-memory busybox sh`.

Existing data needs no migration. Volumes and bind mounts owned by UID 1000
keep working, and `user: "1000:1000"` in the Compose templates still names the
same account.

**Update the Docker wrapper with the image.** On a named volume, the wrapper's
`install-hooks` copies the server's bearer token to the host. Wrappers older
than this change read it by running `/bin/sh` in a helper container, which the
new image does not have. An old wrapper prints no error: the failure is
silenced and `install-hooks` keeps using the copy it made earlier
(`~/.local/share/ai-memory/native-runner/server-token`, or
`%LOCALAPPDATA%\ai-memory\server-token` on Windows), which stays valid while
the server's token does. With no earlier copy (the first `install-hooks` on a
machine) or after the server's token was rotated, the hooks get no token or a
stale one, the server rejects their captures with 401, and `ai-memory status`
reports them as failed deliveries. The current wrapper copies the token with
`docker cp` from a created, never-started helper container instead. To update:

- Linux and macOS: `ai-memory upgrade`. It replaces the wrapper before it
  pulls the image, then re-runs `install-hooks` for the agents you set up.
- Windows: re-run the wrapper install block of
  [Scenario B](windows.md#scenario-b-native-windows-with-docker-desktop), then
  `ai-memory upgrade` and `ai-memory install-hooks --agent <agent> --apply`.

## Updating API keys

```bash
$EDITOR docker/.env.production
scp docker/.env.production "$SERVER:$DEPLOY_DIR/.env.production"
ssh "$SERVER" "cd $DEPLOY_DIR && docker compose up -d"
```

`docker compose up -d` reads the env file and recreates the container
with the new values. No rebuild needed.

## LLM provider choices

The `.env.production.example` defaults to **Kimi 2.6 via OpenRouter**
(openai-compat transport, $0.73/$3.49 per million tokens). Other
options:

| Provider | Model | Approx. cost / consolidation | Notes |
|---|---|---|---|
| anthropic | `claude-haiku-4-5` | ~$0.02 | **Recommended default.** Best balance of speed, restraint, and classification quality. Not a reasoning model. |
| openai-compat (OpenRouter) | `moonshotai/kimi-k2.6` | ~$0.013 | Reasoning model; latency ~2-3 min per consolidation. Fine because consolidation is fire-and-forget. |
| openai | `gpt-5.4-mini` | ~$0.002 | Cheaper, faster alternative. Decent quality. |
| openai-oauth | `gpt-5.5` | ChatGPT subscription | ChatGPT/Codex backend. Run `docker exec -it ai-memory ai-memory auth login openai-oauth` on the server host so `<data_dir>/auth.json` lands in the mounted data volume. |
| copilot | `gpt-5.5` | GitHub Copilot subscription | GitHub Copilot Chat backend. Run `docker exec -it ai-memory ai-memory auth login copilot` on the server host or set `COPILOT_GITHUB_TOKEN`. |
| gemini | `gemini-3.5-flash` | free tier covers personal use | Google hosted, native `responseSchema` structured output. Set `GEMINI_API_KEY` (or `GOOGLE_API_KEY`). |
| openai-compat (Ollama) | `qwen3:32b` | $0 | Self-hosted. Set `AI_MEMORY_LLM_BASE_URL=http://host.docker.internal:11434/v1`. Quality depends on the model. |

> **What we don't recommend:** reasoning-mode models (Kimi-K2.6 in reasoning mode,
> Claude with extended thinking, GPT-o3, Gemini "thinking" variants). They burn
> token budget on internal reasoning before emitting output and hang or emit empty
> responses with the strict-JSON consolidation prompt. If you must use one, turn
> reasoning off. For a vLLM / SGLang-hosted Qwen3-class model the local equivalent
> is `AI_MEMORY_LLM_COMPAT_DISABLE_THINKING=true` (it sends
> `chat_template_kwargs: {"enable_thinking": false}` on every openai-compat
> request); if the engine still truncates the structured payload or returns empty
> content, the job fails fast with a terminal `truncated-response` /
> `empty-content` error instead of retrying.

ai-memory's hosted OpenAI-family providers use `json_schema` strict mode for
structured output. The OpenAI provider normalizes schemars output into
OpenAI's supported subset (`additionalProperties: false`, complete `required`,
generated enum `anyOf`, and plain `$ref` nodes). `openai-compat` local and
gateway endpoints use the same schema-constrained request by default, with a
tolerant fallback for explicit capability rejection or malformed output. Set
`AI_MEMORY_LLM_COMPAT_STRICT=false` for an incompatible endpoint. If you switch
to a niche local model, run a quick `ai-memory llm-test` before trusting it.

Every chat provider bounds each HTTP request at 300 seconds. Slow hosted
gateways (observed with free aggregator tiers) can stream a long completion
past that ceiling and fail every request with `http: error sending request`;
raise `AI_MEMORY_LLM_TIMEOUT_SECS` in the container environment to match the
gateway's worst-case generation time.

## Backups

> **2.0 upgrade note:** the first start of a 2.0 image runs the OKF
> format migration, which archives the entire data dir to
> `/data/backups/` on the volume before touching anything (containers
> are detected automatically; `AI_MEMORY_BACKUP_DIR` overrides). The
> wiki homepage shows the archive's location until you delete it. See
> [`MIGRATION-2.0.md`](MIGRATION-2.0.md).

The data dir is whatever you mounted in `docker-compose.prod.yml`
(default: `/var/opt/docker/utils/ai-memory/data/`). It contains:

```
data/
├── wiki/    # markdown — back up with rsync or git push to a remote
├── raw/    # immutable session log archive
├── db/     # memory.sqlite (FTS5 + entities + page_embeddings)
├── logs/   # daily rolling tracing
└── models/ # reserved for future local embedders
```

For point-in-time consistency:

```bash
ssh "$SERVER" "docker exec ai-memory /usr/local/bin/ai-memory backup --to /data/snapshot-$(date +%F).tar.gz"
scp "$SERVER:$DEPLOY_DIR/data/snapshot-$(date +%F).tar.gz" ./backups/
```

The `ai-memory backup` command uses SQLite's online backup API so
writes during the snapshot are coherent.

For a remote-first backup pattern (rsync the data dir into a git mirror on a
schedule, push to a private repository, paired with a tarball for the DB
and models), see [`docs/backup.md`](backup.md) and the worked example under
[`docs/examples/backup/`](examples/backup/README.md).

## Sharing one server between people or harnesses

A deployed server is the supported way to share a project, whether between
teammates or between several harnesses you run yourself. Check two things
before you hand out the URL.

**One server per data directory.** Point two `ai-memory serve` processes at the
same `data/` (a synced folder, an NFS mount, two containers on one volume) and
they will each run their own writer and their own git handle on the wiki. SQLite
survives it; the wiki and the in-process state do not. Run one server and let
everyone connect to it, which is also what the shared-knowledge model relies
on.

**Check the isolation mode.** Unscoped MCP calls resolve "current project"
through a pointer that, since v1.39, is keyed per caller. The startup line says
which mode is live:

```
active-project isolation mode mode=PerActor …
```

`PerActor` is the default and the one you want on a shared server. `Single` is
a single process-wide slot. That is fine for one harness, but concurrent sessions
then share it, and unscoped **writes** resolve through it too. See
[auto-scope.md](auto-scope.md) and [users.md](users.md#running-for-a-team).

### How much load one server absorbs

Every write goes through a single writer actor, which suits SQLite but sets a
ceiling. These figures were measured, not estimated, with
`cargo test -p ai-memory-store --test writer_throughput -- --ignored --nocapture`:

| concurrent writers | throughput | mean latency |
|---|---|---|
| 1 | 42/s | 23.9 ms |
| 8 | 295/s | 3.4 ms |
| 32 | 698/s | 1.43 ms |
| 128 | 700/s | 1.43 ms |

**The ceiling is ~700 writes/second**, reached around 32 concurrent writers and
flat from there: 128 writers produce the same throughput at the same latency.
Past saturation the server applies backpressure instead of degrading. The queue
is bounded at 1024 with an awaiting send, so a burst larger than the queue slows
its producers down and still lands every write. Nothing is dropped, and nothing
grows without limit.

**Single-writer latency is dominated by `fsync`, not CPU.** One observation per
commit costs about one disk sync; concurrency lets SQLite coalesce WAL commits,
which is why throughput rises 17× while per-write latency *falls*.

For capacity planning: an actively working agent emits on the order of one
lifecycle write per tool call. Even at a pessimistic one tool call per second
per agent, ~700/s is several hundred concurrently active agents, far beyond a
team and beyond most shared installs. Something other than the writer will
break first.

Two caveats before you lean on the numbers. They were taken on a fast local
disk; because the cost is `fsync`, a network filesystem or a slow volume will
be materially lower, which is another reason to keep the data dir on local
storage. They also measure the store, not the HTTP front door; an install that
saturates this is far more likely to be limited by the agent side than by
SQLite.

### Bounding Tokio runtime threads

`AI_MEMORY_WORKER_THREADS` and `AI_MEMORY_MAX_BLOCKING_THREADS` are process-level
environment controls for commands that use the multi-thread Tokio runtime,
including `serve`. They are read once before configuration loading. Current-thread
commands such as `hook`, `hook-drain`, and `healthcheck` do not read or use them, and neither
variable is a `config.toml` key.

For workers, a valid `AI_MEMORY_WORKER_THREADS` overrides Tokio's native
`TOKIO_WORKER_THREADS`; without that ai-memory override, Tokio uses its native
variable and then `available_parallelism()`. The worker value sets an exact
count from 1 through 256. `AI_MEMORY_MAX_BLOCKING_THREADS` sets an additional
blocking-pool cap from 1 through 512; when unset, that cap remains Tokio's
default of 512.

Zero, malformed, non-Unicode, parse-overflowing, and over-limit ai-memory values
are ignored independently and silently. In particular, a rejected worker value
does not clamp the pool to 256: it leaves Tokio's native resolution untouched,
and the result can exceed the accepted range. This early scheduler setup runs
before localization and logging, so it does not emit a separate startup warning.

When both ai-memory values are valid, their combined maximum is 256 worker plus
512 additional blocking threads (768). That is not a hard process-thread limit:
Tokio or other libraries can create other threads, and a native worker fallback
can make the total larger. The blocking pool also serves stdio transport,
DNS, and `spawn_blocking`. With stdio, a cap that is too low can leave work
queued behind the stdin read; in particular, do not treat `1` as a recommended
production setting without a workload-specific saturation test.

## Reclaiming disk space

SQLite does not return deleted space to the filesystem. Deleted rows leave
their pages on a **freelist**, which SQLite reuses as the database grows again.
For a store in steady use that is the right behaviour and needs no attention.

`ai-memory status` reports the figure that decides it:

```
  storage:      2.4 GiB on disk, 610.0 MiB reclaimable (25.4%)
    `ai-memory compact --confirm` would return it (blocks writes while it runs)
```

The advisory line only appears once the backlog is worth acting on. When it
does:

```bash
ssh "$SERVER" "docker exec ai-memory /usr/local/bin/ai-memory compact --confirm"
```

Compaction deletes nothing. It rebuilds the FTS indexes and `VACUUM`s.

On a large store the `VACUUM` can outlast a reverse proxy's timeout (Cloudflare
returns `524` after 120 s while the server keeps compacting). Start it in the
background and follow it instead, with the root bearer token from
[bearer-token auth](#security---bearer-token-auth--encrypted-transport):

```bash
curl -X POST http://homelab:49374/admin/compact \
     -H "Authorization: Bearer $TOKEN" -H 'content-type: application/json' \
     -d '{"confirm": true, "background": true}'          # → 202, state: running
curl http://homelab:49374/admin/compact \
     -H "Authorization: Bearer $TOKEN"                   # state: running | succeeded | failed
```

The status lives in the server's memory: a restart reports `idle` again. The
routes are root-only once the server has users, like every `/admin/*` route.

### Do not schedule an unconditional nightly VACUUM

Avoid a nightly cron entry for it:

- `VACUUM` takes an **exclusive lock** and rewrites the entire database. Every
  write blocks for the duration, which on a large store is minutes. This
  server answers hook traffic, so blocking writes drops captures.
- It needs free disk space of roughly the database's own size, so the nightly
  job also sets a permanent floor on free space.
- Because SQLite reuses free pages, a store in steady use usually has almost
  nothing to reclaim. The nightly run pays the full cost for no benefit on most
  nights.

What leaves a large freelist is a **one-off deletion**: a
`purge-project`, a big retention sweep, a `forget-sweep` over months of
episodic pages. Those happen once rather than on a schedule, and the
destructive commands already offer `--compact` inline for that moment.

If you do want it automated, make it **conditional** on the figure above and
put it in off hours:

```bash
#!/usr/bin/env bash
# /usr/local/bin/ai-memory-compact-if-worthwhile
set -euo pipefail

RECLAIMABLE=$(ai-memory status --json | jq '.storage.reclaimable_bytes')
THRESHOLD=$((1024 * 1024 * 1024))   # 1 GiB — tune to your store

if [ "$RECLAIMABLE" -ge "$THRESHOLD" ]; then
    ai-memory compact --confirm
fi
```

Drive it from a systemd timer (`OnCalendar=Sun 04:00`, `Persistent=true`) or a
host cron entry. A weekly check that usually does nothing costs one cheap
`status` call; a nightly `VACUUM` that usually does nothing costs a write stall
every night.

### What compaction does not do

It is not erasure. The wiki git history keeps page content in its objects and
commit messages, and any backup taken earlier still holds everything. Compaction
returns bytes from the live SQLite file. That is worth doing on its own terms,
but it does not guarantee that content is unrecoverable. See
[lifecycle-ops.md](lifecycle-ops.md) for the full boundary.

## Rolling back

```bash
ssh "$SERVER" "cd $DEPLOY_DIR && \
               docker tag $IMAGE $IMAGE-rollback && \
               docker pull $IMAGE@sha256:<old-digest> && \
               docker tag $IMAGE@sha256:<old-digest> $IMAGE && \
               docker compose up -d --pull never --force-recreate ai-memory"
```

The simplest rollback is to bring back an older image by digest. We
don't ship a `bin/rollback` because the right way is to keep the
prior image tag handy before each deploy (Docker Hub keeps every
push by digest for free).

## Watching logs

```bash
ssh "$SERVER" "docker logs -f --tail 100 ai-memory"
```

Or browse the daily rolling logs on the host:

```bash
ssh "$SERVER" "ls -la $DEPLOY_DIR/data/logs/"
ssh "$SERVER" "tail -100 $DEPLOY_DIR/data/logs/ai-memory.log.$(date +%F)"
```

## Troubleshooting

- **`Connection refused`** on `curl http://<host>:49374/mcp`: the
  container isn't up, or the port mapping is bound to `127.0.0.1`
  instead of `0.0.0.0`. Check `docker ps` on the homelab.
- **`unhealthy`** status: the container is running but its embedded
  `ai-memory healthcheck` probe is failing. Most likely the server is not
  accepting HTTP connections or the data dir's permissions don't match the
  container's user (uid 1000). Fix the data-dir permissions with
  `sudo chown -R 1000:1000 $DEPLOY_DIR/data` on the host. A slower-onset
  cause (days, not minutes) is fd exhaustion from dead-peer connections
  (laptop sleep, a VPN flap) accumulating without TCP keepalive; `serve`
  enables it by default (`tcp_keepalive_secs = 60`, `AI_MEMORY_TCP_KEEPALIVE_SECS`
  to tune or `=0` to disable) (#792).
- **Embedding mismatch after a model change**: startup logs a warning
  when stored `(provider, model, dim)` triples differ from config.
  Hybrid search ignores stale rows until they are re-embedded. Start
  the server normally, then run `ai-memory embed --force` to rebuild
  every project in the workspace, or add `--project <name>` to scope
  the rebuild. Scheduled embedding backfill can also fill missing
  rows when enabled. Moving from `gemini-embedding-2-preview` to
  `gemini-embedding-2` is not a model change: Google documents them as
  the same embedding space, so startup relabels those vectors and logs
  the count instead (see [`docs/llm-providers.md`](llm-providers.md)).
- **Capture looks delayed, or observations are missing**: `ai-memory
  status` reports local hook-spool health: how many events are queued
  client-side, the age of the oldest one, and the total failed-delivery
  attempts:

  ```
    spool:
      pending:    2
      oldest:     15m 0s
      retries:    4
  ```

  An increasing age for the oldest entry signals a delivery backlog.
  If observations are missing with `pending: 0`, run `ai-memory doctor`
  from the affected project checkout. It compares recent local harness
  sessions with the server's capture counts for that project.

  The spool lives in the **client's data directory**, even when
  `AI_MEMORY_SERVER_URL` points at a homelab. On success, `status --json`
  reports `pending`, `oldest_age_ms`, and `retries_total` under `spool`.
  If the server is unreachable, the command exits nonzero, leaves stdout
  empty, and prints the local spool report to stderr.

- **Provider failures**: `ai-memory status` reports passive LLM and
  embedding health from the last real provider call. A fresh process
  reports `unknown` until the server actually uses that role; it does
  not probe providers or spend tokens for health reporting. If provider
  calls fail with `invalid peer certificate: UnknownIssuer` behind a
  TLS-inspecting firewall or antivirus, see
  [https-via-proxy.md](https-via-proxy.md#outbound-llm-calls-fail-behind-a-tls-inspecting-firewall).
- **Container restart loop**: check
  `docker logs ai-memory`. The `ai-memory starting` line at the top
  reports the resolved config; a missing required env var (e.g.
  `LLM_API_KEY` with `openai-compat` selected but no model) will fail
  here with a clear error.
