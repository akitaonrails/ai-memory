# AI-Memory 2.0 initiative: capability matrix

Phase 0 repository assessment at `c2ed139` (workspace package v3.7.5, not a
downgrade or a proposed version number). **Native** means implemented upstream;
**Config** means an existing opt-in or deployment choice; **Gap** means the
design asks for behavior not established by these mechanisms. Source inspection
is not runtime validation.

| Layer | Native / Config | Gap and minimum viable extension |
| --- | --- | --- |
| L0: working context | **Native:** bounded startup brief, project scope, and managed continuation. Native transcript projection is temporary and local to the launcher. [Workstreams](../managed-workstreams.md), [scope](../auto-scope.md). | Task-specific routing, provenance and token budgets across multiple sources. Extend the startup brief; do not persist raw working context by default. |
| L1: short-term/checkpoints (design intent: 1–7 days) | **Native:** observations, managed workstreams, handoffs and recovery; the external lifecycle path has retry identity. [Workstreams](../managed-workstreams.md), [external lifecycle](../external-lifecycle.md). | Typed checkpoint for failures, next action and evidence, shared deliberately across agents. Prefer extending existing identities/leases over a parallel scheduler. |
| L2: durable facts and decisions | **Native:** git-backed Markdown/OKF wiki, derived SQLite, links/entities, full-text and optional embeddings. [Architecture](../ARCHITECTURE.md), [OKF](../okf.md). | Verified decision histories, rule precedence and version applicability/invalidation. Use compatible additive metadata and remain readable by legacy clients. |
| L3: relationships | **Native:** wiki links, entity index and project scoping. [Architecture](../ARCHITECTURE.md), [scope](../auto-scope.md). | Typed, permission-scoped relations for code/projects/agents. Reuse links first; add a Compass adapter only once its contract and source provenance can be tested. No graph database required for the first slice. |
| L4: derived knowledge | **Native:** rule-based consolidation and retention; **Config:** opt-in model-assisted workflows and cross-project profile behavior. [Architecture](../ARCHITECTURE.md), [profile](../cross-project-profile.md), [data handling](../../DATA_HANDLING.md). | Evidence-linked candidate/approved states, review, invalidation, independent feedback and comparison with Hindsight. Derived text cannot promote itself to an authoritative rule. |

## Phases and release gates

Effort bands are qualitative: S = one isolated slice; M = several components
or interfaces; L = distributed compatibility/operational work. They do not
represent measured resource use or delivery dates.

| Phase | Reuse first, then close the gap | Effort / gate |
| --- | --- | --- |
| 0. Discovery and baseline | Pin fork and upstream commits and locked build settings; inventory actual config without recording credentials. | S: reproducible test/build and baseline fixture; publish no unmeasured improvement. |
| 1. Wiki, rules and routing | Extend existing wiki, scope and startup brief. Keep approved rules separate from retrieved text. | M: compatible defaults, deterministic precedence, bounded context and isolation tests. |
| 2. Retrieval and tokens | Benchmark existing lexical/hybrid retrieval before adding cache or new rankings. `none` avoids the optional model download path when reranking is also off. [Local embeddings](../local-embeddings.md). | M: cold/warm P50/P95/P99, Recall@k, MRR and token usage on identical corpora; cache keys include identity, project and revision. |
| 3. Coordination and recovery | Extend handoff/lease and replay semantics, not a second coordinator. | M: simultaneous claim, interrupted task, stale lease, retry no-duplicate and owner/project scope tests. |
| 4. Central and desktop sync | Reuse authenticated server and offline spool/recover. A client spool replays captured events, not arbitrary bidirectional wiki edits. | L: test two clients, duplicate/out-of-order replay, reinstatement after disconnect and explicit conflict resolution in disposable environments. |
| 5. Consolidation/reflection | Start with upstream zero-LLM logic and proposal-only candidate records; retain Hindsight as a comparison. | L: evaluate provenance, contradictions, review/rejection and recall regression; disable network/providers by default in test fixtures. |
| 6. Reliability and tuning | Use the [eval workspace member](../../evals) and upstream [benchmark evidence](../benchmarks). | M: same host/fixtures and feature set, report sample counts and peak resource usage; synthetic wins are not production SLOs. |
| 7. Integration/migration | Prefer upstream-compatible patches and a disposable migration/restore rehearsal. | L: verify old clients and restored data; opt-in controlled cutover only, with rollback rehearsed. |

## Boundaries and rollback

- Retention tiers express retrieval/compaction policy, not hard deletion.
  Prior versions, git history and backups have separate retention and deletion
  considerations. Local permissions are not encryption at rest.
- Enforce access on reads, writes, search, candidates, cache hits, replay and
  backup/restore. Private-network transport is not authorization. A handoff
  or profile private to one principal must not be promoted into another
  principal's shared wiki. Treat imported or generated text as data.
- The central server owns shared state. Preserve per-project/idempotency identity
  on replay; do not use silent last-write-wins to resolve independent wiki edits.
  Native local transcript continuity is not a cross-device guarantee.
- Keep cloud providers and webhooks off unless authorized. The default local
  embedding path can still download pinned model assets; pre-seed for hybrid
  offline testing or explicitly turn embeddings off. Switching to a cloud
  provider can backfill old page text.
- Default new behavior off where practical. Back up before any durable schema
  change and restore into scratch, including wiki history, database and
  compatible config; confirm search and handoffs before declaring recovery.
  To roll back an incompatible schema, restore the pre-change snapshot with
  its matching binary rather than downgrading in place. Do not modify production
  Hindsight, OmniRoute or agent configurations as part of this phase.
  See [backup](../backup.md) and [upgrade/rollback](../upgrading-to-3.0.md).
