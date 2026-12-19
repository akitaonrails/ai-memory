# Native spool recovery: lost ACK after commit

This opt-in loopback test composes the native outbox and post-commit lost-ACK
cases documented in [replay validation](../../docs/ai-memory-2/REPLAY_VALIDATION.md).
It reuses the native server, hook client, and observation reader from the
existing smoke harness; it neither writes spool entries manually nor adds any
runtime feature.

From the repository root:

```sh
python3 -B -m unittest discover -s evals/native_sync -v
cargo +1.95.0 build --locked -p ai-memory-cli --bin ai-memory
python3 -B evals/native_sync/native_spool_lost_ack.py target/debug/ai-memory
```

The unit tests exercise the relay controls with an in-process stand-in, not
durability. Only the final command runs the experiment with a native binary.

1. Offline, stage distinct prompts using two native hook processes and
   two separate disposable homes/outboxes. Verify each native spool has one
   pending event and the server starts empty.
2. A native `recover` for A routes through a loopback-only relay. The relay
   reads the server's `stored` acknowledgment and verifies A's observation
   committed before dropping the reply. Any additional attempts before the
   restart do not reach the server. The first recovery reports an incomplete
   spool and exits 1; other recovery calls must exit 0. A remains pending
   without a change to its recorded identity and payload; B remains untouched.
3. Restart the native server with the same disposable data. Run native
   `recover` concurrently from both existing homes. Confirm the request for A
   is byte-identical and the server responds `replayed`; B is `stored`. Both
   items leave the spool only after the normal response, and the database has
   the same A row plus one B row in the recorded workspace/project.
4. Repeat both recoveries and require no new batch or observation.

The two fixture clients share one random, authorized bearer and one project.
This is not evidence of independent principals, separate machines, changed
payload handling, authority changes, power loss, arbitrary two-way sync,
or downstream effects beyond observation persistence. Do not infer rollout
readiness. Never use production data, credentials, or endpoints for this test.

## Recorded baseline run

The two harness controls and three independent runs of the native smoke passed
on the published upstream Linux x86_64 ai-memory 3.7.5 binary (SHA-256
`74473499a33ea0e8bda4eedc149564c07bd4c430d9be2f270c31002c0343ec31`).
Both existing replay smokes also passed on that binary. This baseline run does
not claim validation of a distinct fork build, changed payload semantics, or
rollout readiness.
