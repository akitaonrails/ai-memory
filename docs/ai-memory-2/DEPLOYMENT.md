# AI-Memory 2.0 deployment runbook

**Status:** Production has not been deployed or migrated. The checkpoint
establishes native loopback evidence only; this runbook does not itself
authorize rollout. See the [implementation status](IMPLEMENTATION_STATUS.md).

## 1. Reproduce locally before provisioning staging

Check out the exact candidate commit on a disposable development host with
the repository-pinned Rust toolchain, build prerequisites from
[the installation guide](../install.md), and Python 3. From the repository root:

```sh
git rev-parse HEAD
cargo build --locked -p ai-memory-cli
python3 -B tests/e2e/handoff_offline_smoke.py --binary target/debug/ai-memory
cargo test --locked -p ai-memory-cli --test suite run_offline::
cargo test --locked -p ai-memory-cli --lib real_hook_router_replay_is_idempotent_and_reports_outcomes
```

Record the commit, artifact checksum, platform, command, and pass/fail counts
without logs containing keys or memory. See [implementation status](IMPLEMENTATION_STATUS.md)
and the [sync gates](SYNC_PROTOCOL.md#acceptance-gates) for what these tests
cover and what they do not.

## 2. Start an isolated staging instance

Use a dedicated host or VM, no production DNS or integrations, synthetic
records, a fresh staging data store, and new restricted test identities. Do
not point a real client at staging. For a Docker host with Compose, from the
same clean candidate checkout:

```sh
docker build -f docker/Dockerfile -t ai-memory:staging-$(git rev-parse --short=12 HEAD) .
docker image inspect --format '{{.Id}}' ai-memory:staging-$(git rev-parse --short=12 HEAD)
```

On that dedicated host, copy the checked-in
[production template](../../docker/docker-compose.prod.yml.example) into a
private staging directory as `docker-compose.yml`. Set `image` to the
candidate just built (record the exact ID; for a registry deployment pin a
digest), map only `127.0.0.1:49374:49374`, and replace the example host path
with a fresh staging directory writable by the template's service UID/GID.
Keep `.env.production` outside version control and mode 0600. Set a newly
generated `AI_MEMORY_AUTH_TOKEN` through protected provisioning, set
`AI_MEMORY_EMBEDDING_PROVIDER=none` for the synthetic baseline, and do not
inherit provider keys or mount a live data directory. Keep the backend
loopback-only until the [TLS and authentication setup](../deploy.md) is tested.
From the staging directory, on a fresh installation:

```sh
docker compose config --quiet
docker compose up -d --pull never
docker compose ps
docker compose exec -T ai-memory ai-memory healthcheck --timeout-ms 3000
```

These are staging instructions, not evidence of a container deployment. The
health check alone does not verify access control, durable state, or the
candidate's application behavior.

## 3. Verify before routing any real traffic

- Exercise authorized project read/write and search with a synthetic canary.
  Verify no auth and wrong-scope identities are denied, and confirm private
  handoffs stay private, can be claimed once, and are not returned on retry.
- Restart using the same staging data volume, then re-read the canary and test
  search. Exercise the pending sync cases from [the sync contract](SYNC_PROTOCOL.md).
- Rehearse [backup and restore](ROLLBACK.md) to a separate empty destination
  with the intended recovery binary. Measure recovery time and data-loss
  window against owner-approved limits. Separately record clean/upgrade/rollback
  compatibility; do not infer it from same-version restore.
- Record version, image digest, secret references (not values), data ownership,
  persistence, start-on-boot, TLS/authorization results, baseline resource
  usage and observations after restart in the private deployment record.
  Record sanitized evidence with the relevant rollout gate.

Only after staging passes and the owner authorizes the production change:
retain the last known-good artifact and take a protected verified backup using
the currently deployed binary. Schedule a window, agree who controls writers
and routing, and start with a limited pilot. Expand only after explicit
sign-off on health, scope isolation, canary checks, and the agreed recovery
and performance thresholds. Treat permission leaks, data loss, duplicate
persisted effects, failed recovery, or breached thresholds as stop conditions.

## 4. Back out

Before traffic is switched, stop staging with `docker compose down` from the
staging directory; omit `--volumes` and retain evidence. Once a pilot is live,
pause writers, disable the pilot and return routing to the known-good service
only if the current data format is compatible. Otherwise restore the verified
snapshot to a separate recovery target, recheck authorization, canaries and
search, reconcile writes acknowledged after the cutoff, then switch routing.
Never run an older binary against unverified migrated data or overwrite the
live store as a first response. See [recovery gates](ROLLBACK.md#before-any-real-rollout)
and [native lifecycle operations](../lifecycle-ops.md).
