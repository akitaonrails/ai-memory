# Durable replay: multi-device rollout gate

Keep the multi-device pilot disabled pending the checks below. This is a
data-correctness gap, not a verified security vulnerability. The
[server sync contract](SYNC_PROTOCOL.md) distinguishes accepted transport
from a definitive per-item durable outcome.

## What the current evidence supports

- The native offline suite checks bounded recovery and changed-content refusal
  for recovery replay. The real-router fixture checks deduplication with
  recovery keys against a single running router; it does not reopen the
  server database, exercise two independent client outboxes, or establish
  ordinary native-hook replay semantics.
  ([Offline tests](../../crates/ai-memory-cli/tests/suite/run_offline.rs),
  [router fixture](../../crates/ai-memory-cli/src/commands/backfill.rs#L2215))
- The store claims the key and appends the observation atomically, then
  distinguishes pending from completed downstream work. Its ordinary key
  identity is project + key, retained for 30 days. The router checks write
  access and the completed replay lookup checks the session owner and agent,
  but the ordinary key record does not bind the original session or compare
  content. A replay outcome therefore does not establish payload equality.
  ([Router](../../crates/ai-memory-hooks/src/router.rs#L6968),
  [reader](../../crates/ai-memory-store/src/reader.rs#L7281),
  [writer](../../crates/ai-memory-store/src/ops.rs#L4688))
- Reserved recovery keys bind the session, agent, kind and a digest of
  selected sanitized observation fields plus event time. This is a narrower
  projection than a general canonical hook payload. Legacy ordinary rows do
  not carry a digest to reconstruct equality from.
  ([Schema](../../crates/ai-memory-store/migrations/V77__recovery_ingest_keys.sql),
  [digest and claim](../../crates/ai-memory-store/src/ops.rs#L4401))

## Exact-retry restart smoke

```sh
cargo build --locked -p ai-memory-cli --bin ai-memory
python3 -B scripts/check-native-replay-restart.py target/debug/ai-memory
```

The smoke starts a native HTTP server on loopback with a random fixture
bearer token, temporary home/config/data/cache directories, and no external
model providers (including explicit opt-out of local embedding downloads).
The relay lets one ordinary
prompt complete and observes its `stored` response, but closes the client
connection without sending a response. The harness confirms the observation
exists and both fixture outboxes are still pending. After a process restart
on the same SQLite database, two independent HTTP clients concurrently
send the original persisted request and another valid request. The first
must receive `replayed`, the second `stored`; the original observation
must remain unchanged, and there must be exactly one additional observation.

This runs against the native binary and real database. The two local
outboxes are harness fixtures, not the installed clients' spool. This does
not validate native drain, power loss, downstream effects other than the
observation write, scope changes, changed-content conflicts, or separate
machines. The full rollout gate remains open.

## Native outbox through an outage

```sh
python3 scripts/check-native-replay-restart.py /path/to/ai-memory --native-spool
```

With the real loopback server stopped, two native `ai-memory hook` processes
stage one synthetic prompt each in separate spool directories. A native
`ai-memory recover` in each directory reports the outage and leaves its
entry byte-for-byte unchanged. After the server restarts on the same address
and database, separate recovery processes drain both spools concurrently.
Each reports exactly one send, no drops or retained work; the disposable
database must have exactly one observation per prompt in the fixture
workspace and project. Repeating both recoveries must send nothing and leave
the database results unchanged. Both clients use the same synthetic bearer,
so this is two process-local spools, not two distinct grants or devices.

This exercises the native spool path but not a dropped acknowledgment after a
native spool write commits. The exact lost-ACK test above exercises a separate
outbox fixture; neither result proves native spool idempotence after a lost
commit acknowledgment or resolves the full rollout gate.

## Before enabling durable ordinary replay

Define a versioned identity for newly staged items: server-resolved scope,
authenticated actor, source/session and an explicit projection of stable data
that affects durable state. Specify how absent event time and sanitization
changes affect comparison. Record comparison evidence atomically with the
first write. Do not interpret a missing legacy digest as proof of equality
or silently change the meaning of existing ordinary ACKs. Preserve the
current fast path for legacy capture unless a measured, compatible migration
replaces it. A conflict or uncertain outcome must not evict local work.

## Acceptance test on disposable infrastructure

1. Use two isolated client data directories, a loopback server and a
   disposable persisted database, with synthetic authenticated writers.
   Stage distinct ordinary events and retain their original identities and
   captured scopes. Do not use production data or credentials.
2. For one event, let the server durably finish, then discard its reply in the
   harness before the client can accept it. Restart the server on the same
   database and both clients on their existing outboxes. Change the active
   selection before draining to check that staged scope is still used.
3. Drain both clients concurrently. Expect a definitive already-applied
   outcome for the exact retry and a stored outcome for the other event.
   Check one persisted observation and one applicable downstream effect per
   logical event, with no effects outside the staged scopes. Check that the
   clients remove only definitively acknowledged entries.
4. In the same authorized fixture, submit inconsistent event content for an
   already-used identity. The durable path must report conflict without
   changing the original or discarding the unresolved local entry. Repeat
   with a writer whose access to the staged project was revoked after
   staging: no success acknowledgment or new effect.

A green in-process duplicate test is not a substitute for this restart
test. Do not enable the pilot until the other gates in the sync contract
also pass.
