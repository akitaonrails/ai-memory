# Phase 4: server and desktop sync contract

This is a proposed pilot contract, not a new sync implementation. Reuse the
native capture and recovery paths before adding any other queue or transport.

## Data ownership and storage

The central server is canonical for shared events and wiki changes. Its
git-backed Markdown and database are managed by the existing server and backup
tools. A desktop can hold a private response cache and local capture outbox;
neither is authoritative. Native harness transcripts stay on their originating
desktop, and only the existing bounded, sanitized export can be replayed into
the service. Never copy a live SQLite file between clients or use it as a
replication format. Use the supported backup flow for restoration; never ship
raw cache, spool, or transcript files to another device.

## Native behavior to retain

- With the server unreachable, the managed launcher defaults to a degraded
  harness run; `--require-server` refuses launch. Capture can spool locally.
  See [managed workstreams](../managed-workstreams.md).
- `ai-memory recover` drains the hook spool and reconciles the local recovery
  journal. For supported harnesses a bounded transcript replay can supersede
  overlapping buffered events. The code quarantines overlapped entries and
  retains completion evidence to prevent reprocessing; spool-only harnesses
  are not silently upgraded to full transcript recovery. Errors or unreadable
  records are reported, not proof that recovery completed.
  See [recovery implementation](../../crates/ai-memory-cli/src/commands/recovery.rs).
- Existing [external lifecycle ingestion](../external-lifecycle.md) already
  supports stable retry identity. It is not arbitrary bi-directional wiki
  sync, a guarantee of indefinite offline history, or a new multi-writer
  database protocol.

## Proposed pilot semantics

1. **Stage.** Use the existing private outbox ahead of any new file format.
   Preserve native event ID, intended workspace/project, source/session,
   and existing event-time and payload identity across retries. Attribute
   actor on server from authenticated credentials, never caller-supplied
   owner text. Do not attach credentials or full logs to exported entries.
2. **Deliver.** Replay captured scope, not the current project selection.
   Check write access for every item. For repeatable retries, the same
   identity plus same canonical payload returns the prior outcome without
   adding a second observation. Same identity with different canonical
   content is a conflict, not an overwrite. Require a definitive per-item
   stored/already-applied outcome before removing that local entry. Timeout,
   a partial/ambiguous response, or an expired credential is not an ACK.
   Report pending, rejected and conflicting entries separately. Retain
   unresolved entries under existing local bounds; signal eviction or expiry
   rather than claiming delivery.
3. **Order.** Keep source/session order where it is available. An independent
   client clock does not establish global order. Track missing dependencies
   explicitly or retry them; a late event must not silently rewrite a newer
   decision. Duplicate delivery is normal under retries; define correctness
   by persisted effects, not by seeing exactly one network request.
4. **Edit, withdraw and delete.** This pilot syncs events only. Offline wiki
   edits are local drafts; submit through the existing authorized server write
   path with a known base version wherever available. If the base is stale or
   no conflict-safe path exists, preserve both versions for manual resolution
   rather than silently choosing the newest clock. Never infer deletions from
   a missing file, expired cache, or an offline client. An explicit authorized
   withdrawal needs a versioned record of intent; it does not imply purge
   from git history or backups. A revoked actor must not regain access via
   replay or stale cache. Do not expose one person's private handoff in shared
   sync results.
5. **Rollback.** Disable the pilot path, preserve unread/rejected local items,
   and return to existing server and recovery behavior. Do not replay the
   same spool through a second worker during rollback. Rehearse backup and
   restoration to scratch with matching binary/config before touching real
   data. Separate an ordinary downgrade from any data restoration.
   See [backup and restore](../backup.md) and [security](../security.md).

## Acceptance gates

| Gate | Evidence / status |
| --- | --- |
| No-server launch | **Passed:** built native debug CLI with isolated HOME, fake shell harness and non-listening loopback address. Default degraded launch ran the harness; `--require-server` did not. |
| Bounded replay; overlap and repeated recovery | Existing [Unix fake-harness integration](../../crates/ai-memory-cli/tests/suite/run_offline.rs) checks a single replay batch, no post-interval events, correlated spool cleanup, retained completion evidence and no second batch on repeat. **Passed** in the native CLI offline suite (8/8, 2.88 s). |
| Same event identity with changed content; stored dedup | Existing [offline integration](../../crates/ai-memory-cli/tests/suite/run_offline.rs) covers mutated replay refusal; [real hook router test](../../crates/ai-memory-cli/src/commands/backfill.rs) covers idempotent ingestion. **Passed:** mutated replay refusal in the native CLI offline suite. The targeted real-hook router test passed (1/1), verifying idempotent ingestion and reported outcomes in-process, not recovery across a server restart. |
| Ambiguous ACK, restart and simultaneous clients | Pending: retry after server commit but before client ACK; restart both sides with queued work; verify one persisted effect, accurate progress, no scope bleed. |
| Permission and out-of-order replay | Pending: expired/revoked writer, sibling project, wrong owner, gaps and reordered events; verify no silent dropping, merging or cross-scope visibility. |
| Offline conflict, deletion safety and rollback | Pending: independent edits to the same base, explicit withdrawal versus missing files, and isolated backup/restore with matching client versions. |

Offline and real-router reproduction:

```sh
cargo +1.95.0 test --locked -p ai-memory-cli --test suite run_offline::
cargo +1.95.0 test --locked -p ai-memory-cli --lib real_hook_router_replay_is_idempotent_and_reports_outcomes
```

Do not enable a multi-device pilot until the pending acceptance gates have
isolated test evidence. No production rollout or credential changes are
required for the tests.
