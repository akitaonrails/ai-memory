# AI-Memory 2.0 implementation status

This branch delivers a Phase 0 evaluation baseline, one Phase 1 API slice,
and verification of one existing native handoff path.
It is not a replacement memory service or a migration release.

| Phase | Status |
| --- | --- |
| 0 – Capability discovery and baseline | Repository [capability matrix](CAPABILITY_MATRIX.md), repeatable scoped retrieval evaluator, Python tests and a real-server synthetic run are complete. Target-hardware and larger held-out measurements are pending. |
| 1 – Wiki rules, indexes and context routing | Partial. The authenticated project briefing endpoint supports opt-in `settled_first=true` using the existing evidence-ranked store query; omitted and false preserve the default shape. Verified by native smoke and the full web crate library suite (369 passed). Task-specific context budgets, index conventions, and the rules/authority contract are not implemented by this branch. |
| 2 – Retrieval and caching | Evaluation slice only. A frozen lexical comparison covers exact, verbose, degraded and negative inputs; no new ranker, cache, or token-optimization mechanism was added. |
| 3 – Coordination and recovery | One native handoff path verified on loopback with two authenticated test users. No handoff or workstream changes; broader coordination and offline recovery remain unverified by this test. |
| 4 – Server/desktop synchronization | [Sync contract and acceptance gates](SYNC_PROTOCOL.md) documented. Native offline suite passed 8/8, including exact replay with mock transport, overlap cleanup and retry idempotency. Multi-device sync, replay across restart after commit with a lost ACK, and deployment remain unverified. |
| 5 – Consolidation and reflection | [Evidence-gate design](REFLECTION.md) only. Existing rule/model pathways remain unchanged. No provider, promotion engine, external reflection, or routing change. |
| 6 – Reliability and resource tuning | Synthetic smoke only. Production load, recovery, and target-host resource budgets are not established. |
| 7 – Controlled integration and migration | Not started. No production deployment, credentials, config, data, schema, migrations, or release automation were changed. |

## Native handoff smoke

Run from the repository root with an already-built binary:

```sh
python3 -B tests/e2e/handoff_offline_smoke.py --binary target/debug/ai-memory
```

Verified on the local native debug binary: a peer could not consume the owner's
private handoff, exactly one of two concurrent owner claims succeeded, and
retry returned no handoff. The test uses disposable data and credentials and
does not exercise disconnected replay or claim Phase 3 completion.

## Next executable step

On an isolated staging installation, freeze a larger authorized fixture and
collect comparable lexical runs before changing the ranker. For the rest of
Phase 1, reuse the existing briefing-budget mechanisms rather than building a
second context service; validate deterministic priority, complete-reference
behavior under tight budgets, private scope, and retrieved content's advisory
status before enabling new defaults. See [benchmark gates](BENCHMARKS.md).

## Rollback

Do not invoke the independent evaluator, and omit `settled_first` to retain
the existing API response. The feature commits can be reverted without a data
migration. Do not touch production memory to roll back this branch.
