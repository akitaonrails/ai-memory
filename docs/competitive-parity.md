# Competitive parity & migration-worthiness

A self-critical internal audit, September 2026, refreshed 2026-10-18 and
2026-11-30 with the research, shipped 3.3–3.7 changes, and unscheduled
evaluation candidates below. Companion to the public
[`comparison.md`](comparison.md) (the fair pitch) and
[`research-2026-landscape.md`](research-2026-landscape.md) (what each competitor
does + what to borrow). This doc asks the question the pitch
cannot:

> **In the goals where we overlap a competitor, are we actually *better*, or did
> we copy their ideas without improving on them? If I already use competitor X,
> is ai-memory worth migrating *to*? What do I gain that X doesn't have, and what
> do I give up?**

The premise being tested: *we do the same basic stuff and have extra to justify
the switch.* Where that premise holds, migration makes sense; where we only matched
(or fell behind), it doesn't. Every ai-memory claim below was verified against the
code rather than the marketing, and competitor claims against their primary
sources. Goals that simply differ from ours are labeled "different buyer, not a
migration target" instead of being forced into a comparison.

## The migration bar

A competitor's user should switch only if ai-memory (a) does the basic thing they
rely on **at parity or better**, and (b) adds something they can't get where they
are. So each verdict rests on two ledgers: **our verified moat** (the
"extra") and **our real gaps** (where "better" is not yet true).

## ai-memory's verified moat (the "extra") - real in code

None of the competitors below has more than one or two of these; none has all.

- **Zero-LLM default path.** Capture, FTS5 + entity + link RRF retrieval, local
  embeddings (`all-MiniLM-L6-v2` default, `intfloat/multilingual-e5-small` and
  `BAAI/bge-small-en-v1.5` in 3.6–3.7), and rule-based summaries all work with
  no API key (invariant #13).
- **Files are the source of truth.** A git-backed markdown wiki (native OKF
  v0.3, backward-compatible with OKF v0.2), committed every
  consolidation pass, so you can `grep`/diff/Obsidian/rsync it. The DB is a
  rebuildable index. Git-backed markdown is now common (Letta's context
  repositories, Supermemory's memoryrepo, EverOS, `tigerless-labs/agent-memory`),
  so what still counts is markdown as the *source of truth* under a zero-LLM
  default.
- **One self-contained binary**: bundled SQLite, vendored libgit2, no sidecar,
  no external DB, no graph server.
- **Cross-harness lifecycle capture** across 20+ harnesses through a typed
  sanitizer boundary (invariants #5/#6), now stamping observation provenance
  (`page_sources`, 3.5) and immutable origin `trust_class` (`operator_authored`,
  `model_generated`, `tool_result`, 3.6).
- **Typed claim-once handoffs + cross-project agent messaging**: protocols, not
  "both agents read the same files."
- **Multi-user shared-within-project** ("pages shared, batons owned", invariant
  #16), self-hosted, with no paid tier.
- **Reproducible retrieval benchmarks**: LongMemEval-S hit@5 0.815 local and
  0.666 zero-LLM through the shipped 2.6 pipeline, 0.951 zero-LLM and 0.945
  local with the 3.0 observation stream, and **0.953 zero-LLM and 0.940 local**
  on the 3.5.0 release run (3.4.3: 0.951 and 0.943; local variance tracked in
  #1854), plus a published pipeline-vs-component decomposition
  ([`benchmarks/`](benchmarks/README.md)). Others publish numbers too (Mem0,
  Zep, Hindsight, EverOS, Cognee, ClickHouse Loom, Caura, MemPalace,
  agentmemory), mostly end-to-end QA with their own reader and judge models.
  The edge is reproducibility; we claim no ranking.

## Migration verdicts, by competitor

Refreshed 2026-11-30. Coding-agent memory leads the star chart, several
app-memory products (Mem0, Supermemory, Hindsight, OpenViking, Cognee) ship
coding-agent plugins, and three late-2026 entrants (`ClickHouse/loom` OSS,
`Trail-Code`, and `tigerless-labs/agent-memory`) join this pass.

| From | Migrate to ai-memory? | You gain | You give up |
|---|---|---|---|
| **claude-mem** (`v17.1.1`; hook capture, LLM observer) | **Yes** for zero-LLM, privacy, multi-harness, or team use; **not obviously** for a solo user invested in its My Work workstation | Zero-LLM capture (it runs an LLM observer over every observation), git-markdown truth instead of SQLite FTS5 + Chroma, text-only privacy caps (v15.12+ defaults to WebP screenshot capture; v15.15 retracted its unmeasured token-savings header), claim-once handoffs, cross-project messaging, multi-user auth without $12/mo Cloud Sync or paid TeamBrain, and a `3.4.0` `ai-memory-importer claude-mem` migration route | Its 3-step `Smart` `mem-search`, native memory-folder and file-read bridges, and v17's My Work Review Stack, Deliverables blob snapshots, and browser session resume (`/web/workstreams` stays read-only by design) |
| **MemPalace** (`v3.12.0`; hook capture, team server) | **Partly**: overlapping goals, different substrate | Git-markdown truth (vs ChromaDB + `hallways.sqlite3` + `drawer_revisions.jsonl`), compiled native hooks without Python `cwd` hazards, claim-once handoffs, typed cross-project messaging, the auth ladder | Its temporal graph and Antigravity Aux Pane explorer (`develop` adds a 3-tool `/mcp/light` endpoint; `ai-memory` 3.7 ships opt-in 12-tool `/mcp?profile=core` with runtime `call_tool` refusal). Its 96.6% / 98.4% R@5 and our hit@5 come from different harnesses, so neither ranks the tools |
| **mcp-memory-service** (`v13.1.0`; fact rows + hook capture) | **Yes** if you liked hook capture + typed edges + published numbers | Files-as-truth wiki pages (vs fact rows and a `v12.8` one-way entity-vault export), claim-once handoffs, typed cross-project messaging (vs its tag-polled hook inbox), construction-level `(workspace_id, project_id, path)` scoping (vs 6 cross-store GHSAs closed across `v12.3`–`v13.0`), reproducible numbers, and its aging set done zero-LLM/reversible/off-by-default | Cloudflare/Milvus replication, runtime custom-ontology DDL, and ONNX DeBERTa NLI. (Both now ship `as_of` temporal queries and `ungrounded` pruned-source flagging.) |
| **basic-memory** (`v1.0.0` GA; file-first markdown) | **Yes** for multi-harness coding continuity; **no** for a personal Obsidian KB with live Cloud co-edit | Ambient 20+-harness lifecycle-hook capture + managed workstreams (no `bm_write` ceremony), one zero-Python binary, git-committed supersession history, claim-once handoffs, cross-project messaging, self-hosted multi-user auth without a Cloud tier, and published retrieval numbers | `bm_man` manual pages, live Cloud collaborative editing, Postgres backend, and `main`'s MCP-served skills. (Both now ship conditional writes, creation-time same-project overlap hints via `similar_existing_pages` / `bm_write`, opt-in local zero-cost reranking, `as_of`, OKF bundles, and 1:1 CLI tool calls.) |
| **agentmemory** (`v0.9.34`; hook capture, KV store) | **Yes** for operability + data ownership | Self-contained binary (no `iii-engine` ELv2 sidecar, no 64-scope KV sharding workaround for a 1 GiB state ceiling), files-as-truth, SQL indexes committed in-txn, zero-LLM summaries and handoffs, typed claim-once handoffs, OIDC/DB auth ladder, and a 3.0 importer for its vault and `ExportData`. Both ship Streamable HTTP MCP (`2026-07-28`), Windows installers, auth-on-by-default, opt-in `core` MCP tool profiles, and opt-in local cross-encoder rerankers | Browser edit/forget (our `/web` UI stays read-only by design), iii console OTEL traces (we ship `explain` timings + Prometheus `/admin/metrics`), P2P mesh sync (`ai-memory-wikisync` is our git answer), npm/`npx` install, image memory, and coordination tools across 54 default tools (`9` in `core`; `ai-memory` defaults to 27 tools and `12` in `core`). Its 2026-10-28 BM25 component eval (84.7% strict recall-all@5, 96.2% any-hit@5) is not like-for-like with our pipeline runs |
| **Claude Code / Codex / Gemini CLI built-in memory** | **Yes** for teams / multi-machine / multi-harness; **not obviously** for a solo dev on one machine in one harness | Cross-machine, cross-harness, team sharing, tool-lifecycle capture, ranked search | Zero setup: built into the CLI with no server to run (our structural trade-off for solo single-harness use; `install.sh`/`install.ps1` + `ai-memory setup` reduce ours to two commands) |
| **Hindsight** (`v1.3.0`; pages-over-facts, 22-agent package) | **Yes** for zero-LLM, files-as-truth, or claim-once handoffs; **no** if you want default-on reranking, multimodal Knowledge Banks, or QA numbers | Zero-LLM default (Hindsight needs an LLM, local, subscription, or Hindsight Inference), git-markdown as source truth (its `Pages` and `v1.2.2` OKF `Observation Tree` project Postgres/Oracle 23ai, or proprietary Rust Memlake in Cloud), one binary, claim-once handoffs, cross-project messaging, opt-in `reranker = "local"` (`hs-rerank-1` in safe Candle), and non-destructive `confidence` + opt-in "dream" rewrite | Published QA + AMB `sdebench` numbers, git-history ingestion, 22-agent hook package (`v0.9.0`), default-on `hs-rerank-1` (ours stays opt-in) and `hs-decide-1-flash`, default-on multimodal Knowledge Banks, and belief-strength active in ranking by default |
| **Mem0** (`v2.2.1` / `ts-v3.3.1`; fact extractor, 10 coding plugins) | **Yes** for coding memory without a cloud key or 30-day cutoff; **no** for app end-user personalization | Zero-LLM, no cloud API key, no 30-day free-tier `add` cutoff (since Oct 26, 2026, Mem0 Free stops accepting `add`s after day 30 without BYOK in Mem0 Cloud), no PostHog, editable git pages, claim-once handoffs, cross-project messaging | `problems_and_fixes` LLM category distillation, cloud user profiles, 10 coding-plugin directories on one runtime, and its broad app-SDK ecosystem (`ai-memory` 3.2/3.3.1 now covers `path_prefix` filtering and failed-tool capture) |
| **Supermemory** (API v5, `server-v0.0.9`; hosted memory API) | **Yes** for data ownership and an open-source self-host; **no** for a managed multimodal second brain | Git-markdown truth, open-source self-hosted server (`server-v0.0.9` is built from non-public code with default-on telemetry), claim-once handoffs, workspace/project scoping (API v5 uses single `/ns/{namespace}` URL paths), zero-LLM default | Per-prompt recall injection, SaaS connectors and multimodal ingestion, managed hosting + SOC 2, coding plugins across 7 harnesses |
| **OpenViking** (`v0.5.6`; context database, 10+ plugins) | **Partly**: different weight class | Zero-LLM single binary (it needs a VLM and added Postgres/`pgvector`, MySQL, and Redis stores), MIT license (vs AGPLv3 + a non-OSI anti-rewrite README clause), claim-once handoffs (`ov-kanban` has no claim guard), per-project multi-user auth | Gateway proxy, Live Context `.md` MCP mounts, `Rules (Beta)`, ACLs and user groups, VLM extraction (`v0.5.2` turned `working_memory` off by default, converging on host-owned compaction) |
| **Cognee** (`v1.6.11`; graph memory, 10+ harness plugins) | **Yes** for file-first zero-LLM continuity; **no** if you need graph queries or SaaS connectors | Git-markdown truth (vs SQLite + LanceDB + LadybugDB files), one zero-LLM binary across 20+ harnesses, claim-once handoffs, cross-project messaging, multi-user auth | Anthropic plugin directory listing, consent-gated repo code-graph indexer, local `recall-receipts.jsonl` and statusline, SaaS connectors (Drive, Gmail, Slack, Obsidian, Granola) |
| **Zep/Graphiti** (`v0.32.1` / `Konig`; temporal KG) | **Yes** for coding continuity (both explicitly position outside coding CLIs); **no** for enterprise graph queries or world-time | One binary on SQLite, zero-LLM, git-markdown files, coding-harness native, `[llm.<task>]` routing (3.4) and optional `decisions-choice` reranking (3.6) | True bi-temporal (world vs observed time), Cypher/BFS queries on Neo4j/FalkorDB/Neptune/`RelateDriver`, custom entity/edge types, hosted Zep (`Konig`) Context MCP |
| **Letta / Letta Code (`v0.34.76`) / MemOS (`v2.0.36`)** | **No** if you want Letta Code as your top-level orchestrator; **yes** if you run harnesses directly | Memory underneath whichever harness you run directly (Letta Code spawns Claude Code, Codex, Cursor, and Antigravity CLI from above and defaults to Letta Cloud), zero-LLM, self-hosted | Letta's reflection/dreaming skills, agent self-edited MemFS, and external coding-worker orchestration |
| **Honcho** (`v3.6.2` / `v3.7.0` tag; Plastic Labs) | **No: different problem.** Models the *human*; we remember the *project* | If misused for coding continuity: file-first git truth, zero-LLM, single-binary self-host, per-project scoping, no mandatory LLM egress | User-psychology reasoning engine (Deriver/Dreamer/Dialectic), `dream_runs` representation history, Postgres RLS multi-tenancy, managed cloud |
| **LiquidLM** (`@liquidlm/cli` `0.1.8`; hosted memory API) | **Weak: different job.** Cloud "second brain" with multimodal RAG | Data ownership (markdown+git), zero-LLM default, single-binary self-host, automatic hook capture, per-project team sharing, no subscription spend | Multimodal ingestion (video/audio/PDF/Office), web app + grounded chat, managed hosting, GitHub-sync connector (its server is closed-source; CLI, SDKs, and skill adapters are MIT) |
| **Engram** (`v3.7.2`; self-hosted coding-agent store) | **Yes**, same lane | Hand-editable git-markdown **wiki** as truth (vs SQLite + prompt-excluded compressed sync chunks), automatic tool-observation capture and compilation (Engram ships hooks for session binding, prompts, subagent handbacks, and compaction, while keeping durable `mem_*` observations agent-curated), typed claim-once handoff batons, cross-project messaging, OIDC/DB auth, published retrieval numbers | Engram's optional self-hosted Go + PostgreSQL `engram cloud serve` chunk-replication server and `engram run -d` daemon UX |
| **EverOS** (`v1.8.0` + `everos-mcp` `v0.2.0`) | **Yes** for zero-LLM/single-binary/team; **no** if you want its 1-bit ANN tier | Zero-LLM default (EverOS requires an LLM for capture/distillation), one binary vs Python + LanceDB, 20+-harness lifecycle capture, typed handoffs/messaging (`ai-memory` 3.2/3.4/3.7 matched foreground embedding slot isolation, `[llm.<task>]` profiles, and `[profile] do_not_record` + `profile/_do_not_record.md` + `min_sessions` corroboration) | 1-bit `IVF_RQ` LanceDB index and optional Milvus backend, published QA (LoCoMo 94.61% re-judged, LongMemEval-S 94.00) and throughput (14–16 hybrid RPS) benchmarks |
| **memU** (PyPI `memu-cli` `0.10.0`; `main` unreleased) | **Partly**: same file-first instinct, different default | Zero-LLM capture/retrieval by default, one binary with Streamable HTTP MCP + 20+ native hooks (memU still has no MCP server, and `main #808` deleted `memu-agent` unknown-agent detection), git-versioned truth | Turnkey Markdown skill-distillation packaging and hosted memu.so cloud |
| **tigerless-labs/agent-memory** (`0.1.0` badge, no release) | **Yes** for true zero-LLM capture, multi-harness breadth, and server/team features | True zero-LLM capture and summaries (its "No API key" mode spawns host `claude -p`/`codex`/`muse`/`hermes` CLIs as headless LLM distillers), one Rust binary vs unreleased Python `uv` checkout, 20+ harnesses vs 4, HTTP server + auth + git commits + claim-once handoffs + cross-project messaging | `mem read --level outline` heading-outline rung and its in-repo 120-episode write-strategy experiment harness |
| **ClickHouse Loom** (`v1.3.0`, Apache-2.0 OSS) | **Yes** for single-binary file-first project memory; **no** if you need server-side AST symbol-staleness retirement or SQL analytics | One binary on SQLite + git-markdown truth (vs Docker + ClickHouse Keeper lease fences or synchronous HA Postgres in front of ClickHouse), zero-LLM session capture (`memory.set_from_messages` needs an LLM key), claim-once handoffs, monotonic non-escalating `trust_class` on MCP `write_page`/`write_pages_batch`/`restore_page` plus `[retrieval] tool_result_weight = 0.85` (3.7), no hook `Read`/`Grep` shunting | Server-indexed symbol token-hash staleness (`fresh`/`moved`/`changed`/`missing` with `retire_removed`), server-enforced `source_class` floor on direct on-disk edits, two-person `proposer != reviewer` gate, Parquet/RAG `knowledge.synthesize` |
| **Trail-Code** (`0.30.5`, MIT; code map + `.trail/learnings`) | **Complement (`graft/` map) or switch memory half**: different primary tool | Automatic zero-LLM runtime session capture across 20+ harnesses (`Trail-Code` saves learnings only when told "save this as a learning"), FTS5/entity/graph/vector ranking, claim-once handoffs, cross-project messaging, multi-user server, and `ai-memory check-diff` over `source_files` (3.7) | Deterministic 28-language tree-sitter/LSP code map (`graft/`) and one-shot `trail init` PR-review comment mining |
| **Caura** (`backend-v3.56.8`; governed fleet memory) | **No: different buyer** (org-scale multi-agent governance) | If misused for one project: file-first git truth, zero-LLM, single-binary self-host, per-project scoping, origin `trust_class` gating (3.6), no LLM egress | Fleet-governance layer (org/team/agent scopes, four trust tiers), cross-agent correction notices with receipts, credential broker, live peer collaboration bus |
| **TencentDB Agent Memory** (`v2.0.4`; proxy fan-in server) | **Mostly no: different capture model** | Hook/MCP capture into a file-first wiki you own (vs API base-URL proxy interception), zero-LLM default (v2 hub needs an LLM), one binary vs Node three-service stack, typed handoffs | Zero-code proxy integration across 9 harnesses, v2 per-asset access control, batch `.zip` skill import, and adjacent **CodeGraph** index |
| **Mem0/Zep app SDKs; Supermemory/OpenViking hosted products; LiquidLM, Honcho, Caura** | different buyer (app personalization, hosted context DB / RAG-as-a-service, user-modeling, org-scale fleet governance), **not migration targets** for those products; coding plugins covered above | n/a | n/a |

Net: for a **self-hosted, multi-harness, team, zero-LLM, data-ownership**
coding-memory use case, ai-memory does the basics and adds things none of them
fully have, so migration is justified. Hook capture, OKF bundles, and
git-backed markdown are now widespread, and several tools ship capabilities we
do not (official plugin-directory listings, git-history ingestion, default-on
local cross-encoders, AST symbol-staleness retirement, per-prompt recall, human
review stacks, end-to-end QA numbers). The premise does *not* hold for app/user
personalization (Mem0/Supermemory/LiquidLM), user-modeling (Honcho), enterprise
graph queries (Zep Konig), top-level harness orchestrators (Letta Code), or a
solo dev content with a built-in harness store.

## Maturity and maintenance (as of 2026-11-30)

Ranked by GitHub stars on 2026-11-30 (Letta's retired V1 repo and active
`Letta Code` repo remain paired). Hindsight (64.3k) moved ahead of MemPalace
(60.8k) for #3, TencentDB Agent Memory (31.3k) moved ahead of agentmemory
(30.7k), and Engram (8.4k) moved ahead of Honcho (8.3k). Full commit dates and
adjacent tools are in
[`research-2026-landscape.md`](research-2026-landscape.md#popularity-and-maintenance-signal-as-of-2026-11-30).

| Project | Stars (~) | Latest release | Maintenance |
|---|---|---|---|
| claude-mem | 120.8k | v17.1.1 (2026-11-29) | active |
| Mem0 | 69.7k | core v2.2.1 (2026-09-25); TS v3.3.1 | active |
| Hindsight | 64.3k | v1.3.0 (2026-11-24) | active |
| MemPalace | 60.8k | v3.12.0 (2026-11-12) | active |
| OpenViking | 43.1k | v0.5.6 (2026-11-24) | active |
| Cognee | 33.7k | v1.6.11 (2026-11-26) | active |
| Zep/Graphiti | 33.2k | v0.32.1 (2026-11-24) | active |
| Supermemory | 31.9k | server-v0.0.9 (2026-10-12); API v5 | active |
| TencentDB Agent Memory | 31.3k | v2.0.4 (2026-11-19) | active |
| agentmemory | 30.7k | v0.9.34 (2026-11-28) | active |
| Letta (V1 server) | 25.6k | 0.16.8, frozen | retired; source on `archive` branch |
| Letta Code | 3.9k | v0.34.76 (2026-11-30) | active |
| MemoriLabs/Memori | 17.8k | v3.3.6 (2026-05-28) | quiet since 2026-10-03 |
| memvid | 17.4k | v2.0.140 (2026-05-27) | no commits since 2026-07-14 |
| memU | 14.6k | PyPI `memu-cli` 0.10.0 stable | active (`main` unreleased) |
| EverOS | 14.0k | v1.8.0 (2026-11-25); `everos-mcp` v0.2.0 | active |
| MemOS | 12.5k | v2.0.36 (2026-11-09) | active |
| Trail-Code | 11.6k | npm 0.30.5 (2026-11-17) | active |
| Engram | 8.4k | v3.7.2 (2026-11-14) | active |
| Honcho | 8.3k | v3.6.2 (2026-11-23); v3.7.0 tag | active |
| basic-memory | 4.8k | v1.0.0 (2026-10-29) | active |
| tigerless-labs/agent-memory | 4.0k | 0.1.0 badge (no release) | active (last push 2026-11-12) |
| mcp-memory-service | 2.2k | v13.1.0 (2026-11-27) | active |
| LangMem | 1.8k | PyPI 0.0.30 (2025-10-27) | quiet (dep bumps only) |
| Caura | 0.6k | backend-v3.56.8 (2026-11-26) | active |
| ClickHouse/loom | 0.3k | v1.3.0 (2026-11-20) | active |
| LiquidLM | closed-source server | `@liquidlm/cli` 0.1.8 (2026-11-14); MIT SDKs | active |

## Did we copy without improving? - the borrowed-ideas audit

The main finding: ai-memory did **not** cargo-cult this field. Of the ideas it
took, most are at parity-or-better; the exceptions are **scoped-but-unfinished
substrate**, each deliberately gated behind "prove it with an eval first." The
remaining risk is that opt-in ideas stay **dormant** because the retrieval
eval has not shown enough benefit to justify activating them by default; the
next evidence gap is reproducible end-to-end QA.

| Borrowed idea | From | Verdict | Detail |
|---|---|---|---|
| Local embeddings (`all-MiniLM-L6-v2`, `multilingual-e5-small`, `bge-small-en-v1.5`) | mcp-memory-service | **BETTER** | Pure-Rust candle (no ONNX/C++ per target), checksum-pinned, default-on with background backfill; 3.6.0 added `intfloat/multilingual-e5-small` (auto `"query: "`/`"passage: "` prefixes) and 3.7 added `BAAI/bge-small-en-v1.5` (auto `[CLS]` pooling and query instruction, `#2571`) |
| Hook capture | mcp-memory-service | **BETTER than the source; parity on breadth, stronger on boundary** | 20+ harnesses + typed sanitizer boundary + backpressure + 3.6.0 `trust_class` origin stamping. Hindsight `v0.9.0` now hooks 22 agents and Cognee/OpenViking/Mem0/Engram wire 10–15+, so our edge is zero-LLM capture and the sanitizer/provenance boundary rather than raw count |
| Versioned supersession | agentmemory | **BETTER** | A concurrent divergent write supersedes while the loser stays reachable (invariant #16); theirs flips `isLatest` |
| Retention-as-formula (decay) | agentmemory | **BETTER** | Real SQL decay math vs in-memory O(N²) Jaccard capped at 1000 rows; 2.4 adds opt-in per-tier half-life curves (identity default) |
| Per-tier retention curves (365/180/90/30) | mcp-memory-service | **SHIPPED (parity), better default** | `[decay.half_life_days]` per tier (2.4, #807); their shape, with the omitted-key default byte-identical to the old single-λ so no upgrade mass-evicts |
| Extractive, zero-LLM compression | agentmemory / mcp-memory-service | **BETTER** | 2.4 tier-down (#808) keeps abstract+summary+regex keep-tokens and drops prose, **reversibly** (git + supersession chain, `restore-page`) and off by default |
| Progressive-disclosure on-start brief + subtree prefix filter | OpenViking / Letta Code (MemFS) | **BETTER on the default path** | SessionStart brief gives every pinned / `_rules/` / `_slots/` page an extractive excerpt before deepening pinned and slot pages, zero-LLM and file-first; 3.2 added pre-rank `path_prefix` filtering on `memory_query` |
| Post-compaction re-grounding anchor | OpenViking / claude-mem / Letta Code | **SHIPPED (3.4 / 3.6.5), safer posture** | `GET /recap?mode=anchor` re-injects first/latest operator prompts after compaction without taking over host transcripts (OpenViking `v0.5.2` had to disable `working_memory` takeover by default), ignores Claude Code subagent compactions (3.4.7), and keeps OpenCode V2 `system` byte-identical for prompt caches (3.6.5) |
| Per-task LLM profiles & quota-aware fallbacks | Graphiti v0.31 / EverOS v1.7 | **SHIPPED (3.4 / 3.5 / 3.6.4)** | `[llm.<task>]` routes each internal workload to its own provider and fallback chain without needing a global provider; `llm_quota_cooldown_secs` (3.5) and queued-consolidation pause on quota exhaustion (3.6.4) prevent retry burn |
| Origin provenance & poisoning gate (`page_sources` + `trust_class` + `tool_result_weight`) | Caura / ClickHouse Loom / MemoryDojo | **SHIPPED (3.5–3.7)** | Compiled pages record exact source observations (`page_sources`), hook ingress stamps immutable `trust_class`, `tool_result`-only sources cannot emit `_rules/`, `memory_patch_page` preserves origin (3.6), `restore-page` preserves `trust_class` (3.6.7, `#2600`), and 3.7 enforces monotonic non-escalating `trust_class` across MCP overwrites/recreations/batches, demotes `tool_result` pages via default `[retrieval] tool_result_weight = 0.85`, and verifies containment in `ai-memory-eval poison` (`#2164`) |
| OpenAI Decisions Choice reranker | Graphiti v0.31 / TencentDB v2.0.3 | **SHIPPED (3.6), opt-in** | `reranker = "decisions-choice"` runs one bounded Choice request per eligible query and retains local RRF order on failure |
| Local zero-LLM cross-encoder reranker (`hs-rerank-1`) | Hindsight v1.2 / basic-memory / agentmemory | **SHIPPED (3.7), opt-in** | `reranker = "local"` runs SHA-256-pinned MIT `hindsight-ai/hs-rerank-1` (114M multilingual ModernBERT) in safe Candle (`0.9647` / `0.0003` parity with Python `CrossEncoder`; `123 ms` / `208 ms` median CPU latency for 10 / 20 candidates on Ryzen 9 7950X3D) |
| Cold-cluster dedup (DBSCAN, adaptive-eps) | mcp-memory-service | **SHIPPED (parity), better safety** | 2.4 (#812) over the bounded cold set (no O(N²)); collapses by **supersede-not-delete** (invariant #16), conservative eps ceiling, zero-LLM, off by default |
| Access-weighted retention (access boost) | mcp-memory-service | **SHIPPED (parity+), closed a real gap** | 2.4 (#798) wired reinforcement into `read_page`, the related-walk, and `explore`: every read path, throttled/async/FTS-exempt |
| Contradiction detection (0.4–0.75 band) | mcp-memory-service | **SHIPPED (parity), advisory-only** | 2.4 (#814) surfaces likely conflicts in `memory_lint` from existing embeddings; zero-LLM, never edits/deletes/persists an edge |
| Surprisal-first + idle/cancel dream scheduling | Honcho (Dreamer) / Supermemory | **SHIPPED (parity), opt-in** | 2.4 (#816) idle-scheduled, cancels on activity, orders most-novel-first; off by default, observable `DreamReport` per run (3.4.0 added `dropped_keep_tokens` audit) |
| Git-as-snapshot | agentmemory | **BETTER** | The wiki files *are* the truth (diffable), rather than a `state.json` dump |
| Viewer: version diff, session timeline/replay, retrieval history, health | agentmemory / Cognee | **SHIPPED (3.0 / 3.5), read-only by design** | Page history with server-side diffs, paged session timeline, recall trace, opt-in per-session `/retrievals` history (3.5), and root-only health panel. Browser edit/forget stays declined (#482; enforced via `clippy.toml`) |
| Recall tracing / metrics | agentmemory (via iii console OTEL) | **SHIPPED (3.0), different shape** | `explain=true` reports per-stream timings, `/web/search` renders RRF contributions, and root-only `/admin/metrics` exposes content-free Prometheus counters and histograms |
| Auth on by default | agentmemory (0.9.30) | **SHIPPED (3.0), new installs only** | `init` on a fresh data dir creates an owner-only root token and requires it; existing installs opt in via `ai-memory auth enable` |
| Pages-over-facts / living pages | Hindsight | **PARITY** (native) | Same architecture, file-first vs their Postgres-first; `settled_first` briefing shipped |
| Cross-session experience/abstraction pass | Letta/Hindsight/surveys | **REAL, ~parity** | ≥2-session evidence guard is real; the pass is LLM-required and **off by default** |
| Typed relation edges | graph camp | **PARTLY SHIPPED** | `memory_read_page include_related` walks `page_links` outward (bounded BFS, #775). Retrieval **RANK weighting by edge type is still not done** (edge kind stays explain-only in `memory_query`) |
| Belief-strength consolidation | Hindsight / mcp-memory-service | **SHIPPED, off by default (parity of mechanism, unproven)** | 2.4 (#815) computes read-time zero-LLM `confidence` over `page_evidence`, foldable into authority behind a **default-0.0, R2-gated** weight with anti-entrenchment guards (`supersession` always wins). Measured 0.000 on the zero-LLM corpus because only consolidation writes `page_evidence` |
| LLM merge/rewrite "dream" pass | Hindsight (Dreamer) / Supermemory ("dreaming") | **SHIPPED, opt-in/off (parity of mechanism, unproven)** | 2.4 (#816) rewrites cold clusters via `apply_batch`, `dry_run` first, JSON-schema output, **never deleting a source** (`restore-page` recovers); off until an R2 quality delta is shown |
| bi-temporal-lite | Zep/Graphiti | **BEHIND by design** | Ingestion-time only; world-time validity deferred (dating facts needs an LLM and breaks the zero-LLM path) |

## Prior gaps and current status

This ledger records what earlier audits asked for, what shipped, and what is
still open. Open and candidate items remain unscheduled evaluations until a
separate decision schedules them.

1. **R2 reproducible eval harness, built (#771/#772) and run.** It was the
   meta-blocker: belief-strength ranking, typed-edge rank weighting, and a
   published accuracy/latency/context-tokens *triple* were all gated on "prove it
   with a number." The full-set FTS→local triple was published on 2026-09-21
   ([`benchmarks/retrieval-ab-r2.md`](benchmarks/retrieval-ab-r2.md)), the
   2026-10-12 decomposition
   ([`benchmarks/longmemeval-s-decomposition-2026-10-12.md`](benchmarks/longmemeval-s-decomposition-2026-10-12.md))
   led to the 3.0 observation stream (zero-LLM FTS hit@5 0.662 → 0.951, local
   0.800 → 0.945), and the 3.5.0 release run measured **0.953 zero-LLM FTS and
   0.940 local** at hit@5 ([`benchmarks/longmemeval-s-3.5.0-release.md`](benchmarks/longmemeval-s-3.5.0-release.md)).
   3.3–3.7 also added `coding-v1`, `abstention`, `retrieval-compare`, a
   development Raw-RAG baseline, and offline `ai-memory-eval poison` (`#2164`).
   Still unrun: belief-strength ranking on an
   LLM-consolidated corpus (it measures 0.000 on zero-LLM runs because only
   consolidation writes `page_evidence`), a full 470-question paid QA run, and
   typed-edge rank weighting (not built).
2. **A zero-LLM / local reranker (candle cross-encoder): shipped opt-in in 3.7.**
   3.6.0 added the native OpenAI `decisions-choice` reranker alongside
   LLM-as-judge, and 3.7 adds `reranker = "local"` (`AI_MEMORY_RERANKER=local`)
   backed by SHA-256-pinned **`hindsight-ai/hs-rerank-1`** (114M, MIT, 8-language
   ModernBERT) in safe Candle, off by default so standard installs incur no
   250 MB download. Live verification matched Python `CrossEncoder` to four
   decimal places (`0.9647` vs `0.0003`) at `123 ms` / `208 ms` median CPU
   latency for 10 / 20 candidates on Ryzen 9 7950X3D. Publishing a full-470
   LongMemEval-S A/B run on `hit@1` and `strict recall-all@5` (`--candidate-local-reranker`)
   remains open.
3. **Activate the dormant substrate: belief-strength now wired, off by
   default (2.4, #815).** `page_evidence` confidence is computed at read
   time (zero-LLM) and can be folded into `PageAuthority` behind a clamped,
   **default-0.0** `[retrieval] belief_authority_weight`, following
   [`design-hindsight-borrowings.md`](design-hindsight-borrowings.md) §3, with
   anti-entrenchment guards built in. It is exposed inertly in `memory_query
   explain` and `memory_status` today; **it does not move ranking until an
   operator sets the weight, and turning it on is gated on a positive R2 delta
   on an LLM-consolidated corpus.** 3.4.0 added `[retrieval] feedback_demotion`
   and `query_signal_weight` (both default `0.0`), while 3.7 enables
   `[retrieval] tool_result_weight = 0.85` by default (`#2164`). Still behind: **typed-edge
   rank weighting** (edge kind stays explain-only) and a `contradicts`
   *authority* cap.
4. **Sharpen the cross-machine story: partly done in 3.0.** `comparison.md`'s
   "cross-machine *by construction*" meant one shared server + manual git/rsync,
   with **no automatic replication** (agentmemory ships a P2P primitive; mcp-memory-
   service has Cloudflare/Milvus; Engram ships self-hosted Postgres `engram
   cloud serve`; claude-mem sells $12/mo Cloud Sync). 3.0 adds the file-first
   answer: the `ai-memory-wikisync` companion syncs a server's wiki with a git
   repository both ways through the public MCP write path, with conditional
   writes (`expected_page_id`/`create_only`, #986), conflicts that need
   `--prefer`, opt-in delete propagation, and a `sync --check` CI gate.
5. **Close the setup-friction gap vs the built-in: narrowed in 3.0–3.4.** This
   remains our structural trade-off for the solo user. `install.sh` (Linux/macOS,
   3.0), `install.ps1` (Windows, 3.1), and Scoop (`scoop install ai-memory`,
   3.4) plus `ai-memory setup` reduce native onboarding to two commands with no
   root or administrator rights, wiring per-user service entries, MCP, hooks,
   and Agent Skills across detected agents. Still open: no npm package, and no
   dedicated `~/.claude/.../memory/` built-in importer yet.
6. **Smaller, competitor-specific closes: shipped across 2.4–3.7 (opt-in,
   defaults byte-identical except `tool_result_weight = 0.85`):** `memory_read_page include_related`/`related_depth`
   (#775), `memory_query answer=true` (#782) and `reasoning: {minimal..max}`
   (#783), `memory_query pin_first` + `memory_briefing.pinned` (#780),
   `memory_query include_superseded=true` (#773), the 2.4 memory-aging set
   ([`design-memory-aging.md`](design-memory-aging.md)), MCP tool behavior
   annotations across all 27 tools, `memory_patch_page` (3.3.0),
   `[llm.<task>]` per-task provider/fallback profiles (3.4.0), post-compaction
   re-grounding `GET /recap?mode=anchor` (3.4.0/3.6.5), `source_files` +
   `page_sources` + non-escalating `trust_class` provenance + `tool_result_weight` (3.4–3.7), `ai-memory call <tool>`
   CLI parity (3.5.0), `decisions-choice` + `local` (`hs-rerank-1`) reranking, and `multilingual-e5-small` + `bge-small-en-v1.5`
   local embeddings (3.6–3.7). **Still unshipped:** typed-edge **rank** weighting
   and a `contradicts` authority cap.
7. **Fix doc staleness the audit surfaced** (accuracy, not features):
   Earlier passes (2026-10-12, 2026-10-13, 2026-10-18) corrected agentmemory's
   `0.967` grep baseline vs LongMemEval-S, Mem0's hybrid fusion, OpenViking's
   local embeddings and TrieHI removal, Supermemory's closed-source server
   binary, Letta's retired V1 `archive` branch, Hindsight's 94.6% AMB run, and
   EverOS's MCP server. The **2026-11-30 pass** updated all three comparison
   documents for `ai-memory` 3.3–3.7 (`3.5.0` `0.953`/`0.940` LongMemEval-S
   run, `[llm.<task>]` routing, `source_files` + `page_sources` + non-escalating `trust_class` + `tool_result_weight`,
   post-compaction anchor, `decisions-choice` and `local` `hs-rerank-1` rerankers, `multilingual-e5-small` and `bge-small-en-v1.5`,
   and upstream OKF v0.3) and fixed stale competitor descriptions: `basic-memory`
   reached `v1.0.0` GA (shipping OKF v0.2, `as_of`, conditional writes, and 12
   `bm_*` tools with mandatory `project`); `mcp-memory-service` `v13.1.0`
   shipped `as_of` and `ungrounded` marking while closing 6 cross-store GHSAs;
   `Engram` `v3.7.2` added lifecycle hooks for session/prompt/subagent
   governance while keeping `mem_*` observations agent-curated, and its `engram
   cloud serve` is self-hosted Go + Postgres rather than paid SaaS; `Cognee`
   `v1.6.11` replaced Kuzu with `LadybugDB` and expanded to 10+ harness plugins;
   `Graphiti` `v0.32.1` removed Kuzu for `RelateDriver` and named Zep's engine
   `Konig`; `Supermemory` cut over to API v5 `/ns/{namespace}`; `Mem0` cut
   free-tier `add` calls to 30 days without BYOK on Oct 26; `agentmemory`
   `v0.9.34` added Streamable HTTP MCP, 64-scope KV sharding, and its 2026-10-28
   BM25 component eval; `memU` deleted `memu-agent` on `main`; `GibsonAI/Memori`
   moved to `MemoriLabs/Memori`; `LiquidLM` opened MIT client SDKs at CLI
   `0.1.8`; and `ClickHouse/loom` (`v1.3.0` OSS), `Trail-Code` (`0.30.5`), and
   `tigerless-labs/agent-memory` were added.
8. **Fleet-scale trust governance: a real gap vs Caura (issue #810).** Our
   multi-user story is per-project (`pages shared, batons owned`, invariant #16)
   with a root→DB-user→OIDC auth ladder, an audit log, and origin `trust_class`
   tracking (3.6). Caura (`backend-v3.56.8`) adds org/team/agent visibility
   scopes, **four cross-fleet trust tiers**, cross-agent correction notices with
   receipts, and an installation credential broker across hundreds of agents.
   This remains off-mission for file-first project memory: say so plainly rather
   than chasing fleet orchestration.

## Gap decisions (2026-10, refreshed 2026-11-30)

Capabilities seen across the field in the October and November 2026 passes, each
with our current status. Verdicts: **SHIPPED**, **EVALUATE (unscheduled)** /
**MEASURE-FIRST (unscheduled)** (recorded candidates only, not committed plans;
build only if scheduled and proven against a number or real demand), **DECLINE**
(conflicts with goals or invariants), **ALREADY** (in the product today).

| Capability seen in the field | Verdict | Why |
|---|---|---|
| Human workstream operations view (claude-mem v14–v17 "My Work") | SHIPPED (3.2) | `/web/workstreams` shows bounded active, interrupted, completed, and empty lifecycle state to the root/operator without exposing checkout paths, native session ids, or transcript content |
| Foreground query capacity isolated from embedding backfill (EverOS v1.4.2) | SHIPPED (3.2) for local inference | Limiting local document inference to one slot while reserving one query slot reduced 8-worker loaded p50/p95 from 74/76 ms to 39/51 ms |
| Structured pre-rank filters (Mem0; basic-memory v0.24/v1.0.0) | SHIPPED (3.2), except author | `memory_query` applies bounded kind, tier, literal path-prefix and exact-array tag predicates before every page-ranking stream. Author stays deferred until null root/anonymous attribution has explicit semantics |
| Per-operation LLM provider/model profiles & fallbacks (Graphiti v0.31; EverOS v1.7) | SHIPPED (3.2 telemetry, 3.4 routing) | `[llm.<task>]` routes consolidation, bootstrap, auto-improve, experience, dream, lint, profile, rerank, and query answers to dedicated providers and fallback chains, with `llm_quota_cooldown_secs` (3.5) and quota-exhaustion pause (3.6.4) |
| Post-compaction re-grounding without host takeover (OpenViking v0.5.2; claude-mem; Letta Code) | SHIPPED (3.4 / 3.6.5) | `GET /recap?mode=anchor` delivers first/latest operator prompts after compaction, ignores Claude Code subagent compactions (3.4.7), and preserves OpenCode V2 `system` prompt caches (3.6.5) |
| Origin provenance & poisoning gate (Caura; ClickHouse Loom; MemoryDojo) | SHIPPED (3.5 `page_sources`, 3.6–3.7 `trust_class`) | Observations carry immutable `trust_class`; `tool_result`-only sources cannot emit `_rules/`; `memory_patch_page` (3.6), `restore-page` (3.6.7, `#2600`), and MCP overwrites/batches (3.7) preserve monotonic provenance; `[retrieval] tool_result_weight = 0.85` demotes `tool_result` pages by default and `ai-memory-eval poison` verifies containment (`#2164`) |
| Document extraction (basic-memory v0.24/v1.0.0; TencentDB v2.0.3; hosted APIs) | SHIPPED (3.2) as an optional companion | Bounded local text/Markdown, text-layer PDF, DOCX, PPTX, XLSX, VTT, or SRT extraction in `ai-memory-importer` (with OOXML fixes in 3.4.7–3.6.1). OCR, images, raw media, and connectors remain out of scope |
| Retrieval recall through capture (several tools rank whole raw sessions) | SHIPPED (3.0) | Observation stream recovered zero-LLM FTS hit@5 from 0.662 to 0.951 (3.5.0: **0.953** FTS / **0.940** local across all 470 questions) |
| OKF v0.3 conformance (`open-knowledge-format` v0.3, 2026-11-18) | SHIPPED (3.7) | Native wiki projections and `export-okf` emit `okf_version: "0.3"` (backward-compatible with `"0.2"` bundles), preserve root `index.md` `title`/`description`/`license`/`x-*` metadata, validate `superseded_by` and §6.2 directory-relative paths with §12.1 v0.2 fallback, accept bare `YYYY-MM-DD` dates and `team:<id>` actors, and enforce dynamic `verified.at >= generated.at` trust-tier currency |
| Local zero-LLM cross-encoder reranker (`hindsight-ai/hs-rerank-1` MIT 114M; basic-memory; agentmemory) | SHIPPED (3.7), opt-in | `reranker = "local"` (alias `hs-rerank-1`) loads SHA-256-pinned `hindsight-ai/hs-rerank-1` (`6bc7caf4`) in safe Candle with calibrated `[0, 1]` sigmoid scores (`0.9647` / `0.0003` reference parity, `123 ms` / `208 ms` median CPU latency for 10 / 20 candidates on Ryzen 9 7950X3D); off by default |
| Zero-LLM code-link & `ungrounded` staleness in `memory_lint` + pre-PR diff check (ClickHouse Loom v1.3; mcp-memory-service v12.7; Trail-Code) | SHIPPED (3.7) | `memory_lint` flags `ungrounded` compiled pages whose `page_sources` observations were pruned and `code_stale` `source_files` drift (locally or via cross-checked `POST /admin/lint`); `GET /api/v1/source-files` and `ai-memory check-diff` match changed git files against linked `_rules/`, `decisions/`, and `gotchas/` pages without an AST indexer or LLM |
| Monotonic `trust_class` non-escalation on full-page overwrite (ClickHouse Loom v1.3 `source_class`) | SHIPPED (3.7) | `memory_write_page` (including `memory_restore_page`) and `memory_write_pages_batch` cap `trust_class` against superseded live versions, decay/reconcile tombstones, and deleted-page audit lineage so MCP overwrites cannot promote `tool_result` or `model_generated` pages |
| Opt-in compact MCP tool profile (MemPalace `/mcp/light`; agentmemory `core`) | SHIPPED (3.7) | Opt-in `/mcp?profile=core`, `mcp-bridge --profile core`, `install-mcp --tool-profile core`, and `serve --mcp-tool-profile core` expose 12 daily tools (`query`, `read_page`, `recent`, `write_page`, `patch_page`, `handoff_list`, `handoff_accept`, `feedback`, `message_list`, `message_pop`, `message_send`, `message_cancel`), fail closed on unknown `?profile=` values, and refuse non-core `tools/call` invocations at runtime |
| Same-project `similar_existing_pages` advisory on `memory_write_page` (basic-memory v0.24/v1.0.0) | SHIPPED (3.7) | Zero-LLM same-`(workspace_id, project_id)` weighted-BM25 hint returning up to 3 overlapping live durable pages on new-page creation (omitted on overwrites, restores, `sessions/*`, `profile/*`, and internal namespaces) so agents merge or patch instead of duplicating |
| `_profile` `do_not_record` + 2-session `pending` corroboration gate (EverOS v1.7.0) | SHIPPED (3.7) | Server `[profile] do_not_record` gates pre-LLM harvest and convergence, per-scope `profile/_do_not_record.md` blocks matching topics permanently without entering the digest or leaking across operators in `share = "user"`, and `[profile] min_sessions` (default 2) holds project-scoped habits in `waiting` until corroborated by a second session or curated source |
| Fair per-project LLM slot scheduling with foreground priority + run-history ring (Hindsight v1.1/v1.3; mcp-memory-service v13.1) | SHIPPED (3.7) | `session_consolidation::claim_next` claims jobs in per-`(workspace_id, project_id)` round-robin order; `LlmSlotScheduler` (`llm_max_concurrent`, `llm_max_background_per_project`) reserves one slot for foreground `QueryAnswer` and `Rerank` calls when `max_concurrent >= 2`, dispatches foreground waiters first, and round-robins queued background projects; `/admin/status` and `/web/health` expose `llm_scheduler` and a 50-entry content-free `recent_runs` ring to root |
| Reversible secret vault / hook Secret Sealing (OpenViking v0.5.6/`main`) | DECLINE | Storing reversible plaintext secrets inside the memory server violates our irreversible pre-persistence secret-scrubbing boundary (`ai-jail` and OS keychains own runtime secret isolation) |
| Browser-spawned headless CLI session resume (claude-mem v15.19) | DECLINE | Violates read-only `/web` (`clippy.toml`) and turns any loopback/token slip into local code execution |
| Editable browser viewer (edit / forget / bulk forget) | DECLINE | The web UI is read-only by design (`frontend-api.md` §10); mutations go through MCP and the CLI |
| Viewer read side: version diff, session timeline/replay, recall trace, retrieval history, health | SHIPPED (3.0 / 3.5) | Page history with server-side diffs, paged session timeline, recall trace, opt-in per-session `/retrievals` (3.5), root-only health panel |
| OTEL traces / metrics | SHIPPED (3.0) as explain timings + content-free Prometheus `/admin/metrics`; OTLP export MEASURE-FIRST (unscheduled) | Content-free span allowlist and `cargo deny` compliance required if ever scheduled |
| Auth on by default | SHIPPED (3.0) for new installs; existing installs opt in via `ai-memory auth enable` | Preserves backwards compatibility for existing loopback installs |
| One-command installer / onboarding | SHIPPED (3.0 Linux/macOS, 3.1 Windows, 3.4 Scoop) | Two-command native setup; no npm package |
| Many-language README | DECLINE | Product UI and 24 guides support `pt-BR` (3.4/3.5) under test guards; multi-language root READMEs rot |
| Large speculative tool surfaces (50+ tools visible by default) | DECLINE | Each tool taxes prompt tokens; we keep 27 tools by default, an opt-in 12-tool `core` MCP profile (3.7), and `ai-memory call <tool>` (3.5) for shell-only hosts |
| Signals between agents | ALREADY | Typed cross-project messaging with exactly-once pop and `to_agent` targeting (3.3) |
| Mesh / P2P sync | ALREADY (3.0) via `ai-memory-wikisync` | Two-way, conflict-aware git sync over the file truth using `expected_page_id` compare-and-swap |
| Durable capture inbox / offline spool | ALREADY | Hook spool, `ai-memory-relay`, `ai-memory recover`, 202/429 backpressure |
| Larger capture caps | Keep ours (2 KB / 16 KiB; configurable `assistant_excerpt_max_bytes` up to 16 KiB in 3.5) | Privacy boundary (invariant 6); pages holding captured text scored 0.968 in the decomposition |
| PaaS deploy templates (Fly, Railway, Render, Coolify) | DECLINE for now | Self-hosted binary/Docker/Nix focus |
| Redis or other external store backends | DECLINE | Invariants 2 and 3 (single-writer SQLite; indexes in the same transaction) and markdown as truth |
| Harness long tail (Droid, Warp, Cline, Kilo, Goose, Qwen Code, Qoder, WorkBuddy, …) | SHIPPED (including Qoder in 3.3, Tencent WorkBuddy in 3.5, and managed Gemini CLI workstreams in 3.6) | Hooks where the harness exposes a lifecycle API; Streamable HTTP / stdio MCP everywhere |
| Image / vision / screenshot memory | DECLINE | Off-mission; the sanitizer boundary is text-only |
| Bidirectional bridge with a harness's own `MEMORY.md` | DECLINE (bidirectional); one-way import EVALUATE (unscheduled) | Two live sources of truth contradict our cross-harness routing rule |
| Obsidian vault export | ALREADY | The wiki is already markdown in git; open `<data_dir>/wiki/<ws>/<project>` as a vault |
| Importing old transcripts | ALREADY | `backfill` replays native transcripts through `/hook`, sanitized |
| Commit ↔ session linking | PARTLY SHIPPED (3.4 `source_files` on pages + managed-run git checkpoints); deeper linking MEASURE-FIRST (unscheduled) | Client-checked `{path, commit}` references keep the server zero-AST |
| Project profile resource | ALREADY | `memory_briefing` plus the cross-project profile (`harvest_prompts = "interactive"` in 3.5; `do_not_record` and `min_sessions` in 3.7) |
| Migration importers from other tools | SHIPPED for agentmemory vault/export (3.0) and claude-mem SQLite families (3.4); Mem0/Supermemory demand-gated (unscheduled) | Importers live in `companions/ai-memory-importer`, never in core |
| Benchmark rigor | SHIPPED (`strict recall-all@k` + `retrieval-compare`); full 470-q QA run EVALUATE (unscheduled) | Pipeline and component numbers, exact SHA-256 dataset pins, `coding-v1`, `abstention`, CI multi-evidence `fractional_recall@5` / `strict_recall_all@5`, and paired `recall-all@k` deltas plus multi-session completion flips in `retrieval-compare` ship (3.7); running the full 470-question paid QA set remains unscheduled |

### Step up, borrow, ignore

Updated 2026-11-30 from the October and November passes. Items shipped in
3.2–3.7 are marked inline; remaining items are **unscheduled evaluation and
borrowing candidates**, not committed plans.

**Shipped since 2026-10-18:**

- Foreground local-embedding slot isolation backed by a contention probe (3.2;
  EverOS v1.4.2).
- Subdirectory/subtree search filter via `path_prefix` on `memory_query` (3.2;
  Mem0, OpenViking).
- Failed-tool capture for Claude Code (`PostToolUseFailure`, 3.3.1) and Cursor
  (`postToolUseFailure`, 3.3.2), surfaced in session summaries and handoffs.
- Per-task LLM provider and fallback routing via `[llm.<task>]` plus quota
  cooldown/pause (3.4.0/3.5.0/3.6.4; Graphiti `LLMRuntime`, EverOS v1.7).
- Post-compaction re-grounding anchor (`GET /recap?mode=anchor`, 3.4.0/3.6.5)
  and `page_sources` + `trust_class` origin provenance (3.5.0/3.6.0).
- Opt-in per-session retrieval history in `/web` (`/retrievals`, 3.5.0) and
  `ai-memory-importer claude-mem` (3.4.0).
- Native OKF v0.3 bundle conformance, preserved root `index.md` metadata,
  `superseded_by` / §6.2 directory-relative path resolution with v0.2 fallback,
  `team:<id>` actors, bare `YYYY-MM-DD` dates, and dynamic `verified.at >=
  generated.at` trust-tier currency (`open-knowledge-format` v0.3; 3.7).
- Zero-LLM `ungrounded` and `code_stale` findings in `memory_lint` / `ai-memory
  lint`, `GET /api/v1/source-files`, `ai-memory check-diff`, non-escalating
  `trust_class` lineage caps across MCP overwrites, checkpoint restores (`#2600`),
  and tombstones, default `[retrieval] tool_result_weight = 0.85` demotion and
  `ai-memory-eval poison` (`#2164`), `BAAI/bge-small-en-v1.5` local embeddings
  (`#2571`), same-project `similar_existing_pages` hints on new `memory_write_page`
  creations, `[profile] do_not_record` + per-scope `profile/_do_not_record.md`
  exclusions plus `[profile] min_sessions` multi-session corroboration, fair
  per-project session consolidation + `LlmSlotScheduler` foreground priority and
  50-entry content-free `recent_runs` telemetry, opt-in in-process
  `reranker = "local"` (`hindsight-ai/hs-rerank-1` MIT 114M ModernBERT in safe
  Candle) plus paired `recall-all@k` comparison in `retrieval-compare` and CI
  multi-evidence recall checks, and the
  opt-in 12-tool `core` MCP profile (`/mcp?profile=core`,
  `mcp-bridge --profile core`, `install-mcp --tool-profile core`,
  `serve --mcp-tool-profile core`) with runtime `call_tool` refusal of non-core
  tools (ClickHouse Loom v1.3, mcp-memory-service v12.7/v13.1, Trail-Code,
  basic-memory v1.0.0, EverOS v1.7, Hindsight v1.3, MemPalace, agentmemory; 3.7).

**Unscheduled evaluation candidates** (gaps or small borrowings worth weighing
if prioritized):

1. **Full-470 LongMemEval-S A/B and end-to-end QA receipts**: benchmark opt-in
   `reranker = "local"` (`--candidate-local-reranker`) across all 470 questions
   on `hit@1` and `strict recall-all@5`, and run one reproducible full-set QA
   receipt (Hindsight AMB `sdebench`).
2. **Smaller UX/eval candidates** carried forward unscheduled: zero-LLM
    git-history bootstrap on first run (Hindsight), terminal-visible brief
    receipt / token-cost audit (Cognee `1.8`, Letta Code), one-way import from
    `~/.claude/.../memory/`, read-only MCP connection mode (OpenViking, Zep),
    and re-checking cold/flagged pages against `page_sources` observations
    (Anthropic dreaming).

**Ignore** (off-mission or conflicts with an invariant): consumer user-psychology
modeling (Honcho), SaaS data connectors in core, graph/ontology DDL, generic
kanban boards, API base-URL proxy capture, virtual network-RPC markdown mounts
(OpenViking Live Context), reversible secret vaults (OpenViking Secret Sealing),
browser-spawned CLI execution (claude-mem), top-level harness orchestration
(Letta Code), multimodal/screenshot memory, hosted clouds, ClickHouse/Postgres
server stacks, hook `Read`/`Grep` shunting (ClickHouse Loom), and live fleet
presence/wake buses (Caura). Per-asset ACLs (TencentDB v2, OpenViking) and
cross-fleet trust tiers (Caura) remain deliberate scope boundaries.

## Bottom line

- **The moat is real and verified:** zero-LLM default, files-as-truth (OKF v0.3,
  backward-compatible with v0.2), one binary, 20+-harness capture with origin `trust_class` tracking,
  claim-once handoffs + messaging, and multi-user shared-within-project. On
  operability, data ownership, and cross-agent/team continuity, ai-memory stays
  ahead of the overlapping tools reviewed here. Competitors lead on official
  plugin-directory listings, default-on local cross-encoders (`Hindsight`
  `hs-rerank-1`), server-side AST symbol-staleness retirement (`ClickHouse
  Loom`), and published end-to-end QA numbers; the gap table above records
  which of those are declined and which remain unscheduled candidates.
- **The borrowed conveniences and aging set ship (opt-in), and 3.3–3.7 closed
  routing, provenance, compaction, and migration gaps.** Alongside 2.4's
  retrieval conveniences and reversible memory-aging set and 3.0–3.2's read-only
  `/web` views, `/web/workstreams`, local-embedding slot isolation, structured
  pre-rank filters, two-command native installers, `ai-memory-wikisync`, and
  `agentmemory`/document importers, 3.3–3.7 added `memory_patch_page`,
  `[llm.<task>]` per-task provider/fallback chains + quota pause + fair `LlmSlotScheduler`, the
  post-compaction anchor (`GET /recap?mode=anchor`), `source_files` +
  `page_sources` + non-escalating `trust_class` poisoning gates + `[retrieval] tool_result_weight = 0.85` + `ai-memory-eval poison`, `ai-memory-importer
  claude-mem`, `decisions-choice` and `local` (`hs-rerank-1`) reranking, `multilingual-e5-small` and `bge-small-en-v1.5` local
  embeddings, `check-diff` + `code_stale`/`ungrounded` lint, and opt-in per-session `/retrievals` history.
- **Retrieval through capture holds steady at 0.953 FTS / 0.940 local (`3.5.0`).**
  The 3.0 observation stream closed the self-inflicted 2.6 capture gap (0.662 →
  0.951 FTS; `3.5.0`: **0.953** zero-LLM FTS and **0.940** local across all 470
  LongMemEval-S questions, vs 0.972 whole-session FTS). 3.7 ships opt-in
  `BAAI/bge-small-en-v1.5` local embeddings, `reranker = "local"` (`hs-rerank-1`),
  `ai-memory-eval poison`, and paired `recall-all@k` comparison;
  still open are a published full-470 `reranker = "local"` A/B run, local
  embeddings sitting slightly below FTS
  with the stream on, belief-strength (`page_evidence`) wired and default-off
  pending an LLM-consolidated eval corpus, and typed-edge **RANK** weighting
  not built.
- **Migration answer:** for the self-hosted, multi-harness, team, zero-LLM,
  own-your-data coding-memory user, yes: we do the basics and add what they
  can't get elsewhere. For app personalization, enterprise graph queries,
  top-level agent orchestrators, org-wide fleet governance, or a solo dev
  content with a built-in harness store, no, and we should keep saying so.
