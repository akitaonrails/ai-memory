# AI-Memory 2.0 implementation status

This branch delivers a Phase 0 evaluation baseline, one Phase 1 API slice,
and scoped evaluation, design and validation for later phases. Phases 2–7
are not complete.
It is not a replacement memory service or a migration release.

Start with the [deployment runbook](DEPLOYMENT.md),
and [agent handoff template](HANDOFF.md). See [context compatibility](CONFLICTS.md)
and [durable replay validation](REPLAY_VALIDATION.md) before changing defaults.

| Phase | Status |
| --- | --- |
| 0 – Capability discovery and baseline | Repository [capability matrix](CAPABILITY_MATRIX.md), repeatable scoped retrieval evaluator, Python tests and a real-server synthetic run are complete. Target-hardware and larger held-out measurements are pending. |
| 1 – Wiki rules, indexes and context routing | Partial. The authenticated project briefing endpoint supports opt-in `settled_first=true` using the existing evidence-ranked store query; omitted and false preserve the default shape. Verified by native smoke and the full web crate library suite (369 passed). Task-specific context budgets, index conventions, and the rules/authority contract are not implemented by this branch. |
| 2 – Retrieval and caching | Evaluation slice only. A [frozen lexical comparison](BENCHMARKS.md#wider-frozen-lexical-evaluation) covers exact, verbose, degraded and negative inputs; no new ranker, cache, or token-optimization mechanism was added. |
| 3 – Coordination and recovery | One native handoff path verified on loopback with two authenticated test users. No handoff or workstream changes; broader coordination and offline recovery remain unverified by this test. |
| 4 – Server/desktop synchronization | [Sync contract and acceptance gates](SYNC_PROTOCOL.md) documented. Native offline suite passed 8/8, including exact replay with mock transport, overlap cleanup and retry idempotency. Real hook router ingestion test passed 1/1. Multi-device sync, replay across restart after commit with a lost ACK, and deployment remain unverified. |
| 5 – Consolidation and reflection | [Evidence-gate design](REFLECTION.md) only. Existing rule/model pathways remain unchanged. No provider, promotion engine, external reflection, or routing change. |
| 6 – Reliability and resource tuning | Synthetic smoke and an isolated same-version [backup/restore rehearsal](ROLLBACK.md) only. Production load, recovery and target-host budgets are not established. |
| 7 – Controlled integration and migration | Rollback and acceptance gates documented; no controlled rollout or migration performed. No production deployment, credentials, config, data, schema, migrations, or release automation changed. |

## Native handoff smoke

Run from the repository root with an already-built binary:

```sh
python3 -B tests/e2e/handoff_offline_smoke.py --binary target/debug/ai-memory
```

Verified on the local native debug binary: a peer could not consume the owner's
private handoff, exactly one of two concurrent owner claims succeeded, and
retry returned no handoff. The test uses disposable data and credentials and
does not exercise disconnected replay or claim Phase 3 completion.

## Next executable steps

1. In isolated staging, freeze a larger authorized held-out fixture; collect
   comparable lexical measurements and privacy/negative checks before changing
   ranker or cache behavior. See the [benchmark gates](BENCHMARKS.md).
2. Reuse existing briefing-budget mechanisms and test deterministic priority,
   complete references under tight budgets, private scope and retrieved
   content's advisory status before enabling new defaults.
3. On disposable clients and server, inject a lost acknowledgment after
   commit, restart, rerun replay and check one persisted effect. Add
   conflicting/out-of-order writes and revoked-actor tests before any pilot.
4. Keep reflection proposal-only pending evidence and policy tests. Do not
   deploy or migrate production as part of this checkpoint. Push only after
   authenticated write access to the destination fork is verified.

## Rollback

Do not invoke the independent evaluator, and omit `settled_first` to retain
the existing API response. The feature commits can be reverted without a data
migration. See the [isolated rollback rehearsal and gates](ROLLBACK.md).
Do not touch production memory to roll back this branch.
