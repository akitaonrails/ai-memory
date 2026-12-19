# Recovery rehearsal and rollout gates

**Verified:** native same-version backup and restore of a synthetic page and
its searchable index into a separate disposable data directory.
**Not verified:** production recovery, old-binary downgrade, host migration,
zero data loss during concurrent writes, or a recovery-time objective.

## Isolated rehearsal

The locally built ai-memory CLI (v3.7.5) used two directories under a newly
created scratch root: `source-data` and the absent `restored-data`. Each server
had a separate temporary HOME and XDG directories, a random temporary bearer
credential, no inherited provider credentials, no proxy, and
`AI_MEMORY_EMBEDDING_PROVIDER=none`. Both bound to independently allocated
loopback ports. No working installation, real project, or remote service
participated. These are the exact CLI argument shapes used; the variables refer
only to paths and endpoints created for the disposable rehearsal:

```sh
# With the isolated source HOME, token and embeddings setting:
"$BIN" serve --transport http --enable-api \
  --bind "127.0.0.1:$SOURCE_PORT" --data-dir "$SOURCE"

# In another process with the same isolated source settings:
AI_MEMORY_SERVER_URL="http://127.0.0.1:$SOURCE_PORT" \
  "$BIN" backup --data-dir "$SOURCE" --to "$ARCHIVE"

# After stopping the source server, with isolated destination settings:
"$BIN" restore --data-dir "$DEST" --from "$ARCHIVE"
"$BIN" serve --transport http --enable-api \
  --bind "127.0.0.1:$DEST_PORT" --data-dir "$DEST"
```

1. Using the source's authenticated `POST /admin/write-page`, seed
   `default/restore-rehearsal:decisions/restore.md` with the standalone marker
   `rollbackcanaryalfazebra`. Record the page ID and verify an authenticated
   direct read and project-scoped search.
2. Back up while the source server is live. Check the resulting native gzip
   tarball for the seeded Markdown and `db/memory.sqlite`. The rehearsal
   inspected member names without extracting the archive separately.
3. Update the same page through the source API after backup, replacing the
   marker with `rollbackcanaryomegazebra`. Confirm the new term is indexed
   and the old term is absent from normal latest-page search. Stop the source.
4. Verify that the destination is absent, is not a symlink, and resolves
   under the newly created scratch root independently of the source. Restore
   to that destination only, without `--force` or `--with-config`. Start the
   restored server with a new temporary destination credential.
5. Verify `GET /api/v1/workspaces/default/projects/restore-rehearsal/pages/decisions/restore.md`
   and `GET /api/v1/search?workspace=default&project=restore-rehearsal&q=<marker>`.
   Repeat the read with the former source credential to make sure the
   destination does not accept it.

**Observed:** the page retained its original ID and exact pre-snapshot Markdown
body. The pre-snapshot marker returned exactly one hit in the intended
project; the later marker returned zero hits. The old source bearer failed
against the restored server with HTTP 401. The archive contained the Markdown
and SQLite backup and did not contain root/hook credential files, raw ledgers,
logs, or models. The restore targeted only the second disposable directory.
No manual reindex was needed in this same-version test.

## Before any real rollout

- Take the backup with the binary currently serving the data. Keep that
  exact executable or image, the backup, and its checksum in independently
  protected storage. Treat the archive as private: it carries wiki and
  database contents and can include in-data-dir configuration.
- Follow the [native lifecycle recovery](../lifecycle-ops.md#backup) and
  [backup coverage](../backup.md) guides. Inventory what the archive does not
  restore (credentials, external configuration, raw ledgers, logs,
  models and host wiring), and plan their separately authorized handling.
  Do not apply an archived config blindly.
- Rehearse on a second destination using the intended rollback binary before
  any traffic switch. Treat same-version restore and downgrade as different
  tests: the native restore can stage and migrate with the binary running it.
  Exercise page and scope authorization, restricted credentials, exact reads,
  search, session/handoff state where relevant, and a representative dataset.
- Prefer a separate restoration target and a deliberate endpoint switch to
  overwriting a working data directory. Pause writers as appropriate,
  record the snapshot cutoff, and reconcile acknowledged writes after it.
  Our deliberate post-snapshot edit did **not** appear after restore: a
  backup is not a replication or replay protocol.
- Require staged sign-off on data integrity, authorization, acceptable
  recovery point and recovery time, and rollback routing before production
  use. This rehearsal did not measure downtime, platform-specific behavior,
  migration compatibility, or backup coverage for the complete deployment.

Stopping the isolated test and discarding its temporary artifacts has no
production effect. No production rollout or restore is authorized by this note.
