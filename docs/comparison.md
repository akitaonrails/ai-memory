# How ai-memory compares

This page is for anyone evaluating ai-memory against another agent-memory tool,
or migrating from one. It aims to be **fair and specific**: what each
approach does well, where ai-memory differs, where others are ahead, and where
other projects reached the same design choices independently. The detailed
analysis behind it is in [`research-2026-landscape.md`](research-2026-landscape.md)
and the per-project research docs; the numbers are from
[`benchmarks/`](benchmarks/README.md), reproducible from the in-repo harness.


## The short version

Most memory tools optimize one of: extracting atomic **facts** (Mem0,
LangMem), a temporal **knowledge graph** (Zep/Graphiti, Cognee), an
agent-editable **memory OS** (Letta, MemOS), a **context database**
(OpenViking), or **hook capture for coding agents** (claude-mem, MemPalace,
agentmemory, and the coding plugins of most of the above). ai-memory keeps
**a git-backed markdown wiki as the source of truth, with a derived index
for retrieval**, captured automatically from lifecycle hooks and shared
across agents and machines.

Coding-agent memory is now the most-starred part of this field, and two
choices that used to set ai-memory apart are now common: several tools keep
memory as git-backed or editable markdown (Letta, Supermemory's memoryrepo,
OpenViking, EverOS), and hook capture is standard in the coding plugins.
What still sets ai-memory apart:

- **Zero-LLM by default.** Capture, FTS5 + entity + graph retrieval, local
  embeddings, and rule-based summaries all work with **no API key**. An LLM is
  opt-in for richer consolidation; nothing requires one.
- **Git-versioned markdown is the source of truth, not a mirror.** The wiki
  is plain markdown + YAML frontmatter, a native
  [Open Knowledge Format](okf.md) (OKF v0.3, backward-compatible with OKF v0.2)
  bundle. You can `grep` it, open it in Obsidian, edit it by
  hand, or `rsync` it. The SQLite index is derived and rebuildable.
- **Claim-once handoffs and typed cross-project messaging.** Quit one agent,
  open another in the same repo, and you get a handoff that is owned and
  claimed exactly once. Projects can message each
  other through a typed queue ([agent messaging](agent-messaging.md)).
- **Per-project multi-user auth on one self-hosted binary.** An auth ladder
  (root → DB-user tokens → OIDC), per-person attribution, an audit log,
  immutable non-escalating origin `trust_class` tracking with default
  `[retrieval] tool_result_weight = 0.85` demotion (3.6–3.7), and the invariant
  that **pages are shared per project while handoffs stay owned**. Bundled SQLite and
  vendored libgit2 mean no external services; it runs on a laptop, a homelab
  box, or a LAN server, with no paid tier.
- **Capture under the harness you already use.** One server; 20+ harnesses
  (Claude Code, Codex, Cursor, Gemini, OpenCode, Kimi, …) feed and read the
  same memory. Replication between servers is not automatic; in 3.0
  the `ai-memory-wikisync` companion adds two-way,
  conflict-aware sync between a server's wiki and a git repository.

It also publishes retrieval numbers, produced by the in-repo harness with full
provenance and measured end to end through the shipped capture pipeline:
LongMemEval-S hit@5 **0.666** zero-LLM and **0.815** with the default local
embeddings in the published 2.6 line. The observation stream in 3.0
(on by default) raises zero-LLM to **0.951** and local embeddings
to **0.945** on all 470 questions, measured on one build with the stream off
and on. The 3.5.0 release run measures **0.953** zero-LLM and **0.940** local
at hit@5 ([report](benchmarks/longmemeval-s-3.5.0-release.md); 3.4.3 measured
0.951 and 0.943); the local mode's run-to-run variance is published and tracked
in #1854. With capture skipped and each raw session indexed whole (component
mode, ranking only), zero-LLM FTS scores 0.972; the
[decomposition report](benchmarks/longmemeval-s-decomposition-2026-10-12.md)
explains the difference.

Other tools publish numbers of different kinds. MemPalace's 96.6% R@5 (raw)
and 98.4% (450 held-out questions) are retrieval-only, the closest in kind
to our hit@5, though from a different harness. agentmemory's 2026-10-28
component evaluation reports 84.7% strict recall-all@5 and 96.2% any-hit@5 for
BM25 on whole supplied sessions (replacing its older 95.2% README headline),
and mcp-memory-service publishes 0.804 R@5. Mem0, Zep, Hindsight, EverOS,
Cognee, ClickHouse Loom, and Caura publish end-to-end QA accuracy, where an LLM
reads the retrieved context and an LLM judges the answer, with their own reader
and judge models and context budgets. None of these is like-for-like with ours
or with each other, so this page claims no ranking; the table under
[where we're behind](#where-were-behind-or-different-by-choice) lists each
setup.

## By camp

| Approach | Representatives | Strength | Trade-off vs ai-memory |
|---|---|---|---|
| Coding-agent hook capture | **claude-mem**, **MemPalace**, agentmemory | Lifecycle hooks tuned for coding CLIs; large user bases; claude-mem v17 adds a My Work Review Stack, Deliverables snapshots, and native memory-folder/file-read bridges; MemPalace v3.12 adds SQLite hallways, Antigravity explorer, and a team server; agentmemory v0.9.34 ships Streamable HTTP MCP | claude-mem runs an LLM "observer" over every observation (SQLite FTS5 + Chroma), defaults to WebP screenshot capture, and sells $12/mo Cloud Sync + paid TeamBrain; agentmemory keeps state in iii-engine's KV store (sharded across 64 scopes to fit a 1 GiB file cap, or Redis) with a one-way Obsidian export; ai-memory adds zero-LLM git-markdown truth, claim-once handoffs, and typed cross-project messaging |
| Fact extractors | Mem0, LangMem | Cheap personalization; Mem0 retrieval fuses semantic + BM25 + entity matches, and `integrations/` ships 10 coding-agent plugin directories with repo, subdirectory, and per-user scopes | Atomic facts lose relational/causal context (see [TriMem](research-2026-landscape.md#4-research-developments-worth-knowing)); LLM extraction; not file-first; Mem0's coding plugins depend on Mem0 Cloud, where free-tier `add` calls stop after 30 days (since the Oct 26, 2026 BYOK cutoff) unless an org LLM key is attached, and require PostHog |
| Hosted memory API (hybrid) | **Supermemory**, **LiquidLM** | Chunk-RAG + LLM temporal fact-graph + per-user profiles in one query; managed connectors (Drive/Notion/GitHub), multimodal, API v5 `/ns/{namespace}` routing; Supermemory's coding plugins capture session traces for seven harnesses while skipping subagents and headless runs | Cloud-first (best features + extraction are paid/hosted); LLM-required quality path; the default store is opaque. Supermemory's `server-v0.0.9` self-host binary is closed-source (lite license, telemetry on by default); LiquidLM's server is closed-source and cloud-only (its CLI `@liquidlm/cli` 0.1.8, SDKs, and skill adapters are MIT) |
| User-modeling / theory-of-mind | **Honcho** (Plastic Labs) | Reasoning-derived model of what each "peer" knows/believes over time; personalizes around the *human* the agent serves | Different problem: it remembers the *user*, ai-memory remembers the *project*. Opaque Postgres, LLM-required (Deriver/Dreamer), multi-service stack; adjacent (shares MCP/plugin delivery) but not a coding-memory migration target. ai-memory borrowed the *conveniences*, not the engine: an opt-in dialectic **answer** over its own hits and a **reasoning** tier now ship (both off by default, LLM-required) |
| Temporal knowledge graph | Zep/Graphiti, Cognee | Bi-temporal "what was true vs believed when"; Cognee 1.6.11 adds SaaS connectors (Drive, Gmail, Slack, Obsidian, Granola), a consent-gated code-graph indexer, and 10+ harness plugins; Zep names its proprietary graph engine Konig | Graphiti v0.32 removed Kuzu, supports Neo4j, FalkorDB, Neptune, or embedded `RelateDriver` (`relate-db`), and explicitly positions Graphiti and Zep outside coding-agent CLIs; Cognee 1.6.11 runs on embedded SQLite + LanceDB + LadybugDB files (with `pplx-embed-v1-0.6b` local vectors) and can start without an LLM key. In both, memory lives in database files rather than git-versioned markdown. ai-memory ships **bi-temporal-lite** on SQLite ([`temporal.md`](temporal.md)) + typed edges ([`typed-edges.md`](typed-edges.md)) for the useful part |
| Memory OS / self-editing | Letta (now Letta Code), MemOS, MIRIX | Agent curates its own tiered memory; Letta's memory is a git repo of markdown files with a `MEMORY.md` index, written by reflection/dreaming skills, and Letta Code v0.34.76 spawns Claude Code, Codex, Cursor, and Antigravity CLI as external coding workers | Token-expensive self-editing; Letta's V1 server is retired and Letta Code orchestrates harnesses from above (defaulting to Letta Cloud), whereas ai-memory sits underneath whichever harness you run directly |
| Context database | **OpenViking** (ByteDance) | Progressive L0/L1/L2 loading; global recall + rerank with subtree filters; editable markdown memories; 10+ coding/agent integrations; Live Context `.md` MCP mounts, `Rules (Beta)`, and a Gateway proxy (`working_memory` off by default since v0.5.2) | Needs a VLM (Ollama works); embeddings are local by default; heavy multi-backend Python+Rust stack (Postgres/`pgvector`, MySQL, Redis); AGPLv3 `LICENSE` plus a non-OSI anti-rewrite/anti-translation clause in its README; its `ov-kanban` task handoff has no claim-once guard |
| Paper-backed pages | **Hindsight** (Vectorize) | "Mental models" (`Pages`) an agent boots from; belief-strength consolidation; open-weight `hs-rerank-1` (MIT, 114M default reranker) and `hs-decide-1-flash`; hooks for 22 coding agents (`v0.9.0`), OKF `Observation Tree` projection, and default-on multimodal Knowledge Banks | Postgres/Oracle 23ai primary in OSS (proprietary Rust Memlake in Cloud); needs an LLM (local via Ollama/llama.cpp, subscription, or Hindsight Inference); `Pages` and the OKF tree are generated projections of the database rather than git-versioned truth. ai-memory ships belief-strength `confidence` + an opt-in LLM "dream" rewrite over a zero-LLM file-first core |
| Fact-row store with hook capture | doobidoo/mcp-memory-service | SQLite(+vec), local ONNX embeddings/rerank/NLI, hook capture + tag-polled inbox, `as_of` temporal queries, `ungrounded` source-deletion flags, one-way vault export, published numbers | Stores fact rows where ai-memory stores git-versioned wiki **pages**, and retrofitted per-store scoping over shared tables (6 GHSAs closed in v12.3–v13.0) where ai-memory keys every row by `(workspace_id, project_id, path)` |
| Platform-native | Claude Code auto-memory, Codex CLI & Gemini CLI local memory | Zero setup, built into the host CLI | Machine-local, **no sync**, single-agent silos (Cursor removed its automated Memories beta in v2.1.x in favor of explicit rules and `AGENTS.md`), no cross-harness tool-lifecycle store, no team sharing |
| **File-first wiki (ai-memory)** | ai-memory, basic-memory, OKF | Human-editable markdown truth + derived index; cross-agent; zero-LLM default with opt-in local `hs-rerank-1` cross-encoder reranking; ai-memory emits OKF v0.3 (backward-compatible with v0.2); `basic-memory` v1.0.0 GA unifies 12 `bm_*` tools with mandatory `project`, conditional writes, `as_of`, and OKF v0.2 | Local cross-encoder reranker is opt-in rather than default-on; LLM-optional means no VLM fact-extraction sophistication |
| File-first wiki (LLM-leaning) | **memU**, **EverOS**, **tigerless-labs/agent-memory** | Markdown source of truth + derived SQLite(+LanceDB/FastEmbed) indexes; offline consolidation and skill distillation; EverOS v1.8.0 ships 1-bit `IVF_RQ` vectors, `everos-mcp` v0.2.0, and throughput/QA benchmarks | LLM-required for capture/distillation (`tigerless-labs/agent-memory` spawns host `claude -p`/`codex`/`muse`/`hermes` CLIs instead of an API key); Python stacks vs one zero-LLM binary; memU has no MCP server and deleted `memu-agent` on `main` |
| Self-hosted coding-agent store | **Engram** | Single Go binary, SQLite+FTS5, lifecycle hooks across Claude Code/Codex/OpenCode/Pi (session binding, prompt capture, subagent handbacks, compaction), `org` scope, `mem_session_summary` handoffs, prompt-excluded git chunk sync, optional self-hosted Postgres `engram cloud serve` | Durable `mem_*` observations remain agent-curated (no raw built-in tool-call capture), and SQLite + compressed sync chunks are the truth rather than a hand-editable git-markdown wiki with typed claim-once handoff batons and cross-project messaging |
| Code-linked shared memory | **ClickHouse Loom**, **Trail-Code** | `ClickHouse/loom` v1.3.0 (Apache-2.0 OSS) links memories to symbol token hashes (`fresh`/`moved`/`changed`/`missing`), enforces monotonic `source_class` provenance, and exports OKF v0.2 bundles; `Trail-Code` (`0.30.5`, MIT) pairs a 28-language tree-sitter code map with git-committed `.trail/learnings/*.md` notes | Loom requires Docker + ClickHouse Keeper leases (or synchronous HA Postgres in front of ClickHouse) and an LLM key for session extraction; Trail-Code never captures sessions automatically at runtime and has no FTS/vector search over learnings or handoff batons; ai-memory stays a single SQLite + git-markdown binary with client-checked `source_files` references surfaced by `ai-memory lint` (`code_stale`) and `ai-memory check-diff` |
| Governed multi-agent / fleet memory | **Caura** | Shared fleet memory (`backend-v3.56.8`): agent/team/org visibility scopes, four trust tiers, audit log, PII flagging, contradiction/supersession, handoff batons, and cross-agent correction notices | Fleet-governance-first on Postgres+pgvector (LLM extraction), hosted option; ai-memory optimizes one project's git-backed wiki with `pages shared, batons owned` and origin `trust_class` tracking rather than org-scale fleet governance |
| Shared memory server (proxy fan-in) | **TencentDB Agent Memory** | One proxy in front of nine harnesses (adding OpenCode and Pi in v2.0.4) distills chats/docs/code into Chat Memory / Skill / Wiki / CodeGraph assets with per-asset access control and event-timestamp-ordered L2 consolidation | Proxy base-URL interception rather than MCP or OS lifecycle hooks; the v2 hub needs an LLM; requires no Tencent DB product (SQLite by default), running as a Node three-service stack vs one file-first binary |

## Maturity and maintenance

This is a crowded, fast-moving field, and nearly every tool compared here is
actively maintained. As of 2026-11-30, all active entries below shipped commits
or releases in November except for the quiet projects named in the table.
Letta's original server is retired (its work continues in Letta Code), while
its GitHub repository remains an active redirect with the old source on an
`archive` branch. `GibsonAI/Memori` moved to `MemoriLabs/Memori` and has been
quiet since 2026-10-03; memvid has had no commits since 2026-07-14.
Coding-agent memory leads the star chart: claude-mem is first (120.8k),
Hindsight moved into third (64.3k) ahead of MemPalace (60.8k), TencentDB Agent
Memory (31.3k) moved ahead of agentmemory (30.7k), and Engram (8.4k) moved
ahead of Honcho (8.3k). Three late-2026 entrants join the table in this pass:
Trail-Code (11.6k), `tigerless-labs/agent-memory` (4.0k), and the now-public
`ClickHouse/loom` OSS repository (0.3k).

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

Adjacent tools, not memory systems: ECC (~313.4k, agent-harness workflow OS),
codebase-memory-mcp (~49.4k, a code graph), context-mode (~34.6k, survives
compaction with a hook-fed per-project SQLite FTS5 store; README now also
pitches a paid hosted Context Mode Gateway), qmd (~31.7k, markdown search),
beads (~29.3k, an issue tracker with `bd remember`), and xerj (~22.9k, a Rust
search engine with a thin `/_memory/{ns}` index wrapper).

Full figures, sources, and per-tool caveats: [`research-2026-landscape.md`](research-2026-landscape.md#popularity-and-maintenance-signal-as-of-2026-11-30).

## How the field validates the approach

Other projects, built on different substrates, arrived at ai-memory's core
design choices independently:

- **OKF standardized file-first.** The [Open Knowledge Format](okf.md) (June
  2026; graduated to `open-knowledge-format/open-knowledge-format` with OKF
  v0.3 on 2026-11-18), markdown + YAML frontmatter with one concept per file
  and no runtime, has become the interop layer for agent memory: `basic-memory`,
  Hindsight, and `ClickHouse/loom` all shipped OKF v0.2 export or validation in
  late 2026. ai-memory's wiki is a native OKF v0.3 bundle (backward-compatible
  with OKF v0.2).
- **Letta moved its memory into git-backed markdown.** Since February 2026
  ("context repositories") every Letta agent's memory is a git repository of
  markdown files with YAML frontmatter and a `MEMORY.md` index, with no vector
  index by default. That is ai-memory's substrate, inside Letta's own harness.
- **Hindsight's paper supports pages over facts.** A competitor on a
  different substrate (Postgres, LLM in the loop) makes its top tier "mental
  models" (`Pages`): living markdown pages a background process rewrites and the
  agent boots from. That is ai-memory's `wiki/` + [auto-improve loop](auto-improvement-loop.md)
  under another name, backed by arXiv:2512.12818.
- **OpenViking uses document memory + a consolidation loop.** ByteDance's
  entrant stores document/directory-scoped memory as editable markdown (not
  atomic facts) with a background extract/merge pass and a "compile" step into
  wikis. That is the same shape as ai-memory's consolidation, from a
  VLM-required starting point.
- **Hook capture became standard.** claude-mem, MemPalace, Mem0, Supermemory,
  Hindsight, OpenViking, Cognee, Engram, and ClickHouse Loom all wire coding
  sessions through harness lifecycle hooks now.
- **The literature backs it.** TriMem (arXiv:2605.19952) argues document/page/
  narrative hierarchies beat atomic-fact stores; the Storage→Reflection→
  Experience survey (arXiv:2605.06716) names cross-trajectory abstraction as
  the frontier, which ai-memory's [experience pass](experience.md) targets;
  MemoryTax (arXiv:2610.29823) shows lossy LLM fact-extraction pipelines can
  trail structured raw-evidence search once ingestion cost and extraction errors
  are counted; and Bemula (arXiv:2610.18052), MemUse (arXiv:2611.01718), and
  MemoryDojo (arXiv:2611.09721) formalize unlearning, trajectory-level point-of-use
  utility, and cross-session poisoning defenses.

ai-memory also **shipped the borrowable ideas** from that research instead of
only cataloguing them: typed relation edges, ingestion-time temporal validity
with `as_of` queries, local (no-key) embeddings as the default, and the
cross-session abstraction pass are all in the product today. The 2.4 line added
five retrieval conveniences, each **opt-in with defaults byte-identical**: a
bounded related-pages graph walk (`memory_read_page include_related`,
basic-memory/LiquidLM), an opt-in dialectic **answer** over hits and a
**reasoning** tier (Honcho, both LLM-required and off by default), a
**pin-before-search** contract (`memory_query pin_first` + a pinned
standing-context briefing, LiquidLM), and a **show-superseded** retrieval knob
over the supersession chains.

The 2.4 line also closed most of the **memory-aging** gap (the decay,
compression, and consolidation machinery the field converged on) on
ai-memory's own zero-LLM, file-first terms (design of record:
[`design-memory-aging.md`](design-memory-aging.md)):

- **Per-tier decay curves** (mcp-memory-service's 365/180/90/30 shape): the
  single global half-life is now a tunable per-tier `[decay.half_life_days]`
  table. The default is the identity, so an upgrade changes no score.
- **Extractive tier-down of cold episodic pages** (agentmemory and
  mcp-memory-service ship extractive, zero-LLM compression as a default):
  instead of evicting a cold page, ai-memory can compact it to its abstract,
  a summary, and a regex-mined keep-token set (paths, URLs, code spans, error
  codes) and drop the prose. This is reversible through git + the supersession chain.
- **Cold-cluster dedup** (mcp-memory-service's DBSCAN): near-duplicate cold
  episodic pages cluster (adaptive-eps DBSCAN over already-stored embeddings)
  and collapse to one survivor. The others are superseded, never deleted.
- **Zero-LLM contradiction flagging** (mcp-memory-service's 0.4–0.75
  cosine band): `memory_lint` now surfaces likely-conflicting pages, advisory
  only, from existing embeddings.
- **Access-weighted retention** (mcp-memory-service's access boost): a page a
  human opens, searches, or reaches through the link graph resists decay like
  a search hit, now on *every* read path.
- **Belief-strength confidence** (Hindsight, mcp-memory-service): a read-time,
  zero-LLM `confidence` per page (distinct-session breadth, recency, live
  `contradicts` count), surfaced in `memory_query explain` and `memory_status`.
- **An opt-in LLM "dream" pass** (Hindsight's Dreamer, Honcho's Dreamer,
  Supermemory's "dreaming"): idle-scheduled, cancel-on-activity,
  surprisal-first cross-session rewrite/merge of cold clusters.

Two of these, belief-strength folded into ranking and the dream pass, change
behavior only where a provider is configured and the operator opts in,
and both are **off by default and gated on a recall eval before they may
default on**. No eval has shown a gain yet (the zero-LLM benchmark corpus
has no consolidation evidence for belief-strength to act on), so ai-memory
claims *parity of mechanism, not a measured quality win*: the code ships,
switched off.
Everything else here is zero-LLM, reversible, and off by default until an
operator turns it on.

## Coming from another tool?

Each entry lists what you gain by moving and what you give up. Where a tool
ships something ai-memory does not, it is named.

- **From claude-mem:** you keep automatic hook capture and progressive
  search. You gain zero-LLM capture (claude-mem runs an LLM "observer" over
  every observation), git-versioned markdown as the source of truth instead
  of SQLite + Chroma, text-only privacy boundaries (claude-mem v15.12+ defaults
  to WebP screenshot capture), the same memory under 20+ harnesses, claim-once
  handoffs, cross-project messaging, and per-project multi-user auth without
  paid Cloud Sync ($12/mo) or TeamBrain. (claude-mem v15.15 retracted and
  removed its earlier unmeasured token-savings header.) You give up its 3-step
  `Smart` `mem-search` workflow, its native memory-folder and file-read bridges,
  and v17's My Work Review Stack, Deliverables snapshots, and browser session
  resume (`/web/workstreams` stays read-only by design). The optional
  `ai-memory-importer claude-mem` command can plan or migrate supported local
  claude-mem SQLite schema families into explicitly mapped existing projects;
  sensitive rows are excluded and live writes use bounded atomic batches.
- **From MemPalace:** you keep hook capture for Claude Code, Codex and Cursor
  and a shared server (now over Streamable HTTP in both). You gain git-versioned
  markdown pages as the source of truth (vs ChromaDB + `hallways.sqlite3` +
  `drawer_revisions.jsonl`), compiled native hooks without Python `cwd` hazards,
  claim-once handoffs, typed cross-project messaging, and the auth ladder. You
  give up its temporal graph and Antigravity Aux Pane explorer (`develop` adds a
  3-tool `/mcp/light` endpoint; `ai-memory` offers an opt-in 12-tool
  `/mcp?profile=core`, `mcp-bridge --profile core`, and
  `install-mcp --tool-profile core` profile with runtime `tools/call` refusal of
  non-core tools). Its 96.6% / 98.4% R@5 and our hit@5 are
  both retrieval-only, from different harnesses, so neither number ranks the
  tools.
- **From agentmemory:** you keep automatic hook capture for coding agents,
  Streamable HTTP MCP (`2026-07-28`), and keyless operation by default. You gain
  markdown in git as the source of truth (agentmemory v0.9.34 keeps state in
  iii-engine's KV store, sharding its graph index across 64 scopes to fit a
  1 GiB file cap, or Redis, with a one-way Obsidian export), session summaries
  and handoffs without an LLM key (agentmemory's summarize step does nothing
  without an explicit provider), one process instead of a Node worker plus the
  iii-engine binary, workspace/project isolation with adversarial tests,
  per-user auth with DB tokens and OIDC, claim-once handoffs and cross-project
  messaging, guarded backup/restore/purge, and no runtime dependency under the
  Elastic License (iii-engine's engine is ELv2). You give up editing and
  forgetting memories in a browser (the 3.0+ web UI adds page history with
  diffs, a session timeline, a recall trace, per-session retrieval history, and
  a health panel, while staying read-only by design), the iii console's
  OpenTelemetry traces (ai-memory has per-stream timings in `explain=true` and
  root-only Prometheus `/admin/metrics`), its coordination tools (leases,
  actions, routines, signals, sentinels across 54 default tools), mesh sync
  (the nearest equivalent is the git-based `ai-memory-wikisync` companion),
  image memory, the two-way Claude `MEMORY.md` bridge, PaaS deploy templates,
  an npm package (ai-memory installs natively on Linux, macOS and Windows in
  two commands via `install.sh` or `install.ps1` then `ai-memory setup`, with
  no `npx` route). Both ship opt-in local cross-encoder rerankers. Its 2026-10-28
  BM25 component evaluation (84.7% strict recall-all@5, 96.2% any-hit@5) and
  our pipeline numbers are not like-for-like. To move your data, the
  `ai-memory-importer` companion reads agentmemory's Obsidian vault
  (`agentmemory-vault`) or its `ExportData` JSON (`agentmemory-export`), and
  `ai-memory doctor` flags agentmemory MCP entries and rules-file guideline
  blocks left behind; see
  [Coming from agentmemory](cookbook.md#coming-from-agentmemory).
- **From Mem0 / a fact extractor:** you keep automatic capture, while memory
  compiles into readable **pages** you can open and edit rather than opaque fact
  rows. Both fuse lexical and semantic retrieval (Mem0 combines semantic, BM25
  and entity matches; ai-memory fuses FTS + entity + graph + local vectors). You
  gain capture and retrieval with no cloud API key, no 30-day free-tier `add`
  cutoff (since Oct 26, 2026, Mem0's Free plan stops accepting new `add` calls
  after day 30 unless an org BYOK LLM key is attached in Mem0 Cloud), and no
  PostHog telemetry, plus handoffs and cross-project messaging. (ai-memory
  3.3.1+ also captures failed Claude Code and Cursor tool calls, and 3.2+
  filters by `path_prefix`.) You give up Mem0's `problems_and_fixes` LLM
  category distillation, its cloud user profiles, and its broad app-SDK
  ecosystem alongside its 10 coding-agent plugin directories.
- **From Zep/Graphiti:** you get bi-temporal-lite (`as_of`, version-filtered
  search), typed edges, `[llm.<task>]` per-task routing (3.4), and an optional
  `decisions-choice` reranker (3.6) in one binary, without standing up Neo4j,
  FalkorDB, Neptune, or Graphiti v0.32's embedded `RelateDriver` (Kuzu was
  removed). Graphiti and Zep (`Konig`) explicitly position themselves outside
  coding-agent CLIs. You give up true world-time validity, Cypher/BFS graph
  queries, custom entity/edge types, and hosted Zep's Context MCP server with
  per-user OIDC sign-in and a write kill switch.
- **From Cognee:** you gain git-versioned markdown as the source of truth
  (Cognee 1.6.11 keeps memory in SQLite + LanceDB + LadybugDB files, replacing
  archived Kuzu), 20+ harnesses on one zero-LLM binary, claim-once handoffs,
  cross-project messaging, and per-project multi-user auth. You give up its
  SaaS connectors (Drive, Gmail, Slack, Obsidian, Granola), its consent-gated
  repo code-graph indexer, per-prompt `recall-receipts.jsonl` and statusline in
  its Claude Code plugin (`cognee-integrations` spans 10+ harnesses), and its
  listing in Anthropic's official plugin directory.
- **From Letta / Letta Code:** both keep memory as git-versioned markdown
  files. The difference is architectural direction: Letta Code (`v0.34.76`) acts
  as the top-level orchestrator that spawns Claude Code, Codex, Cursor, and
  Antigravity CLI as external coding workers around a Letta agent's MemFS repo
  (with Letta Cloud as the default backend), while ai-memory sits underneath
  whichever harness you run directly, zero-LLM by default and self-hosted. You
  give up Letta's reflection/dreaming skills, agent self-edited memory, and
  external-worker orchestration.
- **From Claude Code's built-in memory (or Codex / Gemini CLI local memory):**
  the same "remember my project" convenience, synced across machines and agents,
  searchable, usable by a team, and capturing tool lifecycle, where native
  harness memories remain machine-local single-agent silos.
- **From basic-memory (`v1.0.0` GA):** both use file-first Markdown + OKF
  (ai-memory targets OKF v0.3 with v0.2 compatibility; basic-memory ships OKF
  v0.2),
  conditional writes, creation-time same-project overlap hints
  (`similar_existing_pages` on `memory_write_page` / `bm_write`), `as_of`
  temporal reads, structured filters, and 1:1 CLI tool invocation (`bm tool` /
  `ai-memory call`). You gain automatic 20+-harness
  lifecycle-hook capture and managed workstreams (no manual `bm_write`
  ceremony), one self-contained Rust binary without a Python runtime,
  git-committed supersession history, claim-once handoffs, cross-project
  messaging, self-hosted multi-user auth without a Cloud tier, and published
  retrieval benchmarks. Both offer local zero-cost reranking (`reranker = "local"`
  in ai-memory, off by default); you give up `bm_man` tool
  manual pages, live Cloud team co-editing, and `main`'s MCP-served skills.
- **From mcp-memory-service (`v13.1.0`):** the switch is fact-rows to
  git-versioned wiki pages (human-editable markdown truth, vs its `v12.8`
  one-way Obsidian entity-vault export), typed claim-once handoffs, and typed
  cross-project [agent messaging](agent-messaging.md) (vs its tag-polled hook
  inbox), backed by construction-level `(workspace_id, project_id, path)`
  isolation (`mcp-memory-service` had to close 6 cross-store GHSAs across
  `v12.3`–`v13.0` while retrofitting store scopes). Both now support `as_of`
  point-in-time queries. On aging you keep per-tier decay curves, extractive
  compression, DBSCAN cold-cluster dedup, access boosts, and 0.4–0.75-band
  contradiction detection, done **zero-LLM by default, reversibly**
  (`restore-page`), and **off by default** (`memory_lint` also flags `ungrounded`
  compiled pages once all `page_sources` observations are pruned); you give up
  its Cloudflare/Milvus sync, runtime custom-ontology DDL, and ONNX DeBERTa NLI.
- **From Supermemory / LiquidLM (a hosted memory API):** you trade a cloud
  vault and a managed multimodal RAG service for a self-contained binary whose
  memory lives in git-versioned markdown you own and works zero-LLM by
  default. Supermemory's API v5 routes by `/ns/{namespace}` URL paths, its
  coding plugins capture session traces across seven harnesses (skipping
  subagents and headless runs by default), and its `server-v0.0.9` self-hosted
  binary remains closed-source; LiquidLM's cloud server is also closed-source,
  while its CLI (`@liquidlm/cli` 0.1.8), SDKs, and checksum-guarded skill
  adapters are MIT. You give up their multimodal ingestion
  (video/audio/PDF/Office), consumer web app + grounded chat, managed hosting,
  and Supermemory's per-prompt recall injection; you gain data ownership, no
  required API spend, offline operation, claim-once handoffs, per-project team
  sharing, and opt-in pin-before-search and related-page graph walks. The jobs
  differ: they build a general "second brain," while ai-memory remembers *this
  repo*.
- **From Hindsight (`v1.3.0`):** you trade a Python + Postgres/Oracle 23ai
  service (or proprietary Rust Memlake in Hindsight Cloud) that needs an LLM
  for a self-contained binary that runs zero-LLM by default and keeps memory in
  git-versioned markdown as the source of truth (Hindsight's `Pages` and `v1.2.2`
  OKF `Observation Tree` are projections of the database). The consolidation
  shape ships on 2.4 (`confidence` + opt-in "dream" rewrite, never deleting a
  source, off by default and eval-gated). Both share memory across coding agents
  in one repository. You give up its git-history ingestion, its 22-agent hook
  package (`v0.9.0`), default-on `hs-rerank-1` reranking (ai-memory ships
  `hs-rerank-1` opt-in via `reranker = "local"` so the default startup downloads
  nothing) and `hs-decide-1-flash` decision model, default-on multimodal
  Knowledge Banks, and published QA / `sdebench` benchmarks.
- **From OpenViking (`v0.5.6`):** you trade a multi-backend Python+Rust stack
  (Postgres/`pgvector`, MySQL, Redis) under AGPLv3 plus a non-OSI anti-rewrite
  README clause that needs a VLM for a zero-LLM single binary under MIT.
  OpenViking's L0/L1/L2 progressive tiers map onto ai-memory's extractive
  tier-down and session-start brief, and OpenViking `v0.5.2` turned
  `working_memory` off by default after host compaction friction, matching
  ai-memory's lightweight post-compaction anchor (`3.4.0`). You gain claim-once
  handoffs (its `ov-kanban` has no claim guard) and per-project multi-user auth;
  you give up VLM extraction, Live Context `.md` MCP mounts, ACL user groups,
  and its Gateway proxy.
- **From Engram (`v3.7.2`, self-hosted coding-agent store):** both are
  single-binary, SQLite+FTS5, project/workspace-scoped, and keyless. Engram now
  ships lifecycle hooks across Claude Code, Codex, OpenCode, and Pi for session
  binding, prompt capture, passive subagent handbacks, and compaction, while
  still relying on agent `mem_*` calls for durable observations (no raw built-in
  tool-call capture) and keeping SQLite + prompt-excluded compressed git chunks
  as truth. Moving to ai-memory switches to automatic tool-observation capture
  compiled into a hand-editable git-markdown **wiki**, plus typed claim-once
  handoff batons, cross-project messaging, OIDC/DB multi-user auth, and
  published retrieval numbers; you give up Engram's optional self-hosted Go +
  Postgres `engram cloud serve` chunk-replication server.
- **From memU / EverOS / `tigerless-labs/agent-memory` (file-first,
  LLM-leaning):** you keep markdown as the source of truth, while ai-memory's
  core capture, retrieval, and summaries run **zero-LLM by default** in one
  binary instead of requiring an LLM provider (`EverOS`, `memU`) or spawning the
  host CLI (`claude -p`/`codex`/`muse`/`hermes`) as a headless distiller
  (`tigerless-labs/agent-memory`), and instead of running a Python stack.
  ai-memory matches EverOS's foreground/background local-embedding slot split
  (`3.2`), `[llm.<task>]` per-task routing (`3.4`), and `do_not_record`
  exclusions plus multi-session profile corroboration (`3.7`). You give up memU's
  turnkey skill-distillation packaging and memu.so cloud (note memU deleted
  `memu-agent` on `main`, while PyPI `memu-cli 0.10.0` remains latest stable
  with no MCP server), and EverOS `v1.8.0`'s 1-bit `IVF_RQ` LanceDB index,
  optional Milvus backend, and published end-to-end QA and throughput
  benchmarks.
- **From ClickHouse Loom (`v1.3.0`) or Trail-Code (`0.30.5`) (code-linked
  memory):** `ClickHouse/loom` (Apache-2.0 OSS) tracks symbol token-hash
  staleness (`fresh`/`moved`/`changed`/`missing`) and monotonic `source_class`
  provenance, while needing Docker + ClickHouse Keeper leases (or synchronous HA
  Postgres in front of ClickHouse) and an LLM key for session fact extraction;
  `Trail-Code` pairs a 28-language tree-sitter code map (`graft/`) with manual
  git-committed `.trail/learnings/*.md` notes ("save this as a learning") and no
  runtime session capture, FTS/vector search over learnings, or handoffs.
  ai-memory keeps git-backed Markdown as the live store in one SQLite binary,
  captures sessions zero-LLM across 20+ harnesses, stamps non-escalating origin
  `trust_class` with default `[retrieval] tool_result_weight = 0.85` demotion and
  `ai-memory-eval poison` verification (`3.6`–`3.7`, `#2164`), and records
  optional client-checked `source_files: [{path, commit}]` (`3.4`) surfaced by
  `ai-memory lint` (`code_stale`) and `ai-memory check-diff` (`3.7`) without
  server-side AST symbol indexing.
- **From Caura (`backend-v3.56.8`, governed multi-agent fleet memory):** a
  different buyer. Caura optimizes org-scale fleet governance (agent/team/org
  visibility scopes, four trust tiers, audit log, PII flagging, plus November's
  handoff batons and cross-agent correction notices) on Postgres+pgvector with
  LLM extraction. ai-memory shares the multi-agent/multi-user goal at *project*
  scope (`pages shared, batons owned`, invariant #16) with a self-hosted auth
  ladder, audit log, non-escalating origin `trust_class` gating, and default
  `[retrieval] tool_result_weight = 0.85` demotion (`3.6`–`3.7`), without
  fleet-wide trust tiers. If you need cross-fleet governance across hundreds of
  agents, use Caura; if you want file-first, zero-LLM, single-binary project
  memory, use ai-memory (see [`competitive-parity.md`](competitive-parity.md)).
- **From TencentDB Agent Memory (`v2.0.4`, proxy fan-in server):** you trade a
  Node three-service proxy that intercepts nine harnesses' API base URLs
  (adding OpenCode and Pi in `v2.0.4`, distilling Chat Memory / Skill / Wiki /
  CodeGraph assets) for a file-first binary that captures through OS lifecycle
  hooks and stores git-versioned markdown you own. Despite the name, TencentDB
  Agent Memory needs no Tencent database (SQLite by default). You give up its
  zero-code proxy integration, the v2 hub's per-asset access control, and its
  CodeGraph code index (adjacent codebase intelligence); you gain hook capture,
  a git-markdown wiki, typed handoffs, and zero-LLM operation.

## Where we're behind, or different by choice

- **Workstream operations are now visible to operators.** `/web/workstreams`
  presents trusted lifecycle states for managed workstreams without exposing
  checkout paths, native session ids, or transcript content. It deliberately
  does not infer blocked or review-ready states from untrusted prose.
- **Structured page filters are available before ranking.** `memory_query` and
  `GET`/`POST /api/v1/search` accept `kind`, `tier`, literal `path_prefix`, and
  exact-array `tag` filters across normal, scoped, global, historical, profile,
  and pinned results (`#2492`). `as_of` remains the valid-time control. Author
  filtering is intentionally deferred until null root/anonymous attribution has
  explicit semantics.
- **Local foreground embedding is isolated from background writes.** A
  real-model probe demonstrated CPU contention, so `local_capacity` scales total
  in-process slots to `(cores / 2).clamp(2, 6)` (`2..=6` slots), always
  reserving 1 slot for foreground query embedding while capping background
  document embedding to the remaining `1..=5` slots. Hosted providers retain
  their existing concurrency policy; the LLM reranker remains separately bounded
  and fail-open.
- **Per-task LLM profiles, fallback chains, and fair per-project slot scheduling
  now ship (3.4–3.7).** Root-only status JSON and `/web/health` report bounded
  calls, outcomes, latency, estimated tokens, provider-reported usage, live
  `llm_scheduler` slot counts, and a 50-entry content-free `recent_runs` ring
  without recording prompts or outputs. `[llm.<task>]` routes consolidation,
  bootstrap, auto-improve, experience, dream, lint, profile, rerank, and query
  answers to dedicated providers and fallback chains (with
  `llm_quota_cooldown_secs` in 3.5 and queued-consolidation quota pause in
  3.6.4). `LlmSlotScheduler` (`llm_max_concurrent`,
  `llm_max_background_per_project`) reserves a slot for foreground interactive
  calls (`query_answer`, `rerank`), caps per-project background calls, and
  round-robins queued background projects alongside `session_consolidation::claim_next`
  (3.7, inspired by Hindsight v1.3 and mcp-memory-service v13.1).
- **Origin provenance and client-checked file links ship; server AST code
  indexing does not.** Pages record observation provenance (`page_sources`,
  3.5), non-escalating origin `trust_class` blocking `tool_result`-only `_rules/`
  writes plus default `[retrieval] tool_result_weight = 0.85` demotion and
  `ai-memory-eval poison` verification (3.6/3.7, `#2164`), and optional
  `source_files: [{path, commit}]` (3.4) checked zero-LLM by `memory_lint` /
  `ai-memory lint` (`ungrounded` and `code_stale`) and `ai-memory check-diff`
  (3.7). Unlike `ClickHouse/loom`, the server does not parse code symbols or
  auto-retire memories on git commits.
- **Document extraction is optional and text-first.** The standalone importer
  turns one explicit local text/Markdown, text-layer PDF, DOCX, PPTX, XLSX,
  VTT, or SRT file into attributed, sanitized markdown with
  bounded parsing and a conditional write. Unlike hosted multimodal products or
  Hindsight's Knowledge Banks, it has no connectors, OCR, image understanding,
  or raw media transcription.
- **Marketplace reach is narrower than harness support.** ai-memory ships its
  own Claude Code and Codex marketplace plugins and `ai-memory setup` detects
  and wires installed agents across Linux, macOS, and Windows. It is not listed
  in Anthropic's or OpenAI's official plugin directories, and long-tail agents
  use setup/MCP recipes where no native plugin format exists.
- **No end-to-end QA number.** We publish retrieval hit@5; Mem0, Zep,
  Hindsight, EverOS, Cognee, ClickHouse Loom, and Caura publish end-to-end QA
  accuracy with a reader and a judge model. Our opt-in `answer=true` synthesis
  (2.4) has only an early, small-sample QA result (see
  [`benchmarks/retrieval-ab-r2.md`](benchmarks/retrieval-ab-r2.md)), so it is
  not a headline claim.
- **No git-history ingestion.** Hindsight ingests a repository's git history
  on first run. ai-memory's `backfill` replays native agent transcripts, not
  commits (`ai-memory bootstrap` summarizes git log and docs only when an
  opt-in LLM provider is configured).
- **Recall is injected at session start and after compaction, not on every
  prompt.** Supermemory's plugins and OpenViking's gateway inject recall per
  turn. ai-memory's hooks inject the session brief at session start and a
  cache-preserving operator-prompt anchor (`GET /recap?mode=anchor`, 3.4/3.6.5)
  after context compaction; mid-session recall is an explicit agent tool call.
- **Session retrieval history is in `/web`, not inline in the terminal.** 3.5.0
  added an opt-in per-session `/retrievals` dashboard beside `/web`'s recall
  trace, while the terminal session itself shows no compact card listing
  injected memories (unlike Cognee 1.8's local `recall-receipts.jsonl`).
- **Retrieval through capture, and local cross-encoder reranking stays opt-in.** Through the
  shipped pipeline, LongMemEval-S hit@5 is 0.815 with local embeddings and
  0.666 zero-LLM (2.6); the 3.0 observation stream raised them to 0.945 and
  0.951, and the 3.5.0 release run measures **0.940** local and **0.953**
  zero-LLM ([report](benchmarks/longmemeval-s-3.5.0-release.md)). Ranking the
  same raw sessions whole scores 0.972 zero-LLM
  ([decomposition](benchmarks/longmemeval-s-decomposition-2026-10-12.md)). 3.6.0
  added checksum-pinned `intfloat/multilingual-e5-small` for non-English wikis
  and the native OpenAI `decisions-choice` reranker, and 3.7 adds checksum-pinned
  `BAAI/bge-small-en-v1.5` (`#2571`), opt-in in-process `reranker = "local"`
  backed by SHA-256-pinned MIT `hindsight-ai/hs-rerank-1` in safe Candle
  (matching Python `CrossEncoder` to four decimal places, `0.9647` vs `0.0003`,
  at `123 ms` / `208 ms` median CPU latency for 10 / 20 candidates on Ryzen 9
  7950X3D), and paired `recall-all@k` comparison in `retrieval-compare`. The
  default path keeps `reranker` off so first boot downloads no 250 MB model, and
  a full 470-question LongMemEval-S A/B run with `reranker = "local"` has not
  been published yet.
- **Belief-strength and the dream pass ship, but off, with no proven win yet.**
  The 2.4 memory-aging set includes the two pieces that could move retrieval
  *quality*, folding belief-strength `confidence` into ranking authority and
  the LLM "dream" rewrite of cold clusters, and both remain **off by default and
  gated on a recall eval that has not shown a gain yet**. We claim parity of
  *mechanism* with Hindsight/mcp-memory-service here, not a measured recall or
  QA improvement.
- **Headline benchmark comparability.** Published numbers in this field
  measure different things:

  | Tool | Number | Kind | Setup |
  |---|---|---|---|
  | ai-memory 3.5 | LongMemEval-S hit@5 0.953 FTS / 0.940 local (3.4.3: 0.951 / 0.943; 3.0: 0.951 / 0.945; 2.6: 0.666 / 0.815) | Retrieval through capture | In-repo harness, all 470 questions; component mode FTS 0.972; local variance tracked in #1854 |
  | MemPalace | 96.6% R@5 raw, 98.4% held-out (450 q) | Retrieval only | Different harness; `v3.12.0` fixed NDCG normalization |
  | agentmemory | 2026-10-28 BM25: 84.7% strict recall-all@5, 91.7% fractional, 96.2% any-hit@5 (470 q) | Retrieval, component | Whole raw sessions, no daemon/hooks/vectors/reranker, `.ndjson.gz` receipts (replaces older 95.2% README headline); `coding-agent-life-v1` BM25 14/15 vs `grep` 15/15 |
  | Mem0 | LongMemEval 94.4, LoCoMo 92.5 (BYOK table: 88.0–93.5% at $0.86–$158.55 / 1k adds), BEAM 64.1 (1M) / 48.6 (10M) | End-to-end QA, LLM-judged | Managed platform, top-200 budget; harness defaults to gpt-4o reader and judge; 10.2–18.5s p95 add latency in BYOK table |
  | Zep | LongMemEval 90.2%, LoCoMo 94.7% | End-to-end QA, LLM-judged | gpt-5.4 reader and judge, cross-encoder rerank, ~5K context tokens; no public harness |
  | Hindsight | LongMemEval-S 94.6%, LoCoMo 92.0%, BEAM-10M 64.1%; AMB `sdebench` 60–61/61 | End-to-end QA & coding tasks | AMB harness (~43.6K tokens/q on LongMemEval); `sdebench` (61 tasks × 3 runs) shows flat solve rate alongside lower corrections & session $/task (excludes server LLM spend) |
  | EverOS | LongMemEval-S 94.00, LoCoMo 94.42 (94.61% re-judged in v1.7.0) | End-to-end, LLM in the loop | Re-judged LoCoMo uses `dial481/locomo-audit`; `v1.8.0` also publishes 14–16 hybrid RPS / 120–140 keyword RPS at 169k memories |
  | Cognee | LoCoMo 90.7–91.3% audited (1,762 q) / 85.2–85.6% unfiltered (1,986 q); BEAM 0.79 (20 q) / 0.67 (10M) | End-to-end QA, LLM-judged | `gpt-5-mini` ingest/QA, `gpt-5.1` judge; report discloses chunk date annotations, `top-k 20`, attribution rules, and judge rules were tuned on the same 10 conversations |
  | ClickHouse Loom | LongMemEval-S 98.6% R@30, 92.0% fixed `gpt-5` reader, 96.6% `memory.ask`; LoCoMo 89.6% | Retrieval & end-to-end QA | Self-reported over top-200 memories (`gpt-5` reader); coding evals omit server extraction/ClickHouse cost |
  | Caura | LongMemEval-S 92.2% (GPT-4o judge) / 90.2% (Gemini 3.5 Flash-Lite), LoCoMo 77.9% | End-to-end QA, LLM-judged | Vendor `BENCHMARKS.md` |
  | Supermemory | 95% Recall@15 (README), 97% "Recall@20" (research page) | Mixed | `memorybench #96` switched LoCoMo judging to Mem0's topical-match prompt and excluded adversarial items from headline score |

  None of these is like-for-like, and only ours and agentmemory's 2026-10-28
  BM25 component run ship reproducible in-repo scripts with per-question
  receipts.
- **No VLM fact extraction.** Because the default path is zero-LLM, ai-memory
  does not do the LLM-per-turn atomic extraction the fact-extractor and
  LLM-required systems build on. Consolidation is opt-in and page-shaped.
- **Not a graph database.** ai-memory chooses bi-temporal-lite on SQLite over a
  full temporal knowledge graph. It covers the useful 80% without the graph-query surface.
- **Single server, not SaaS.** There is no hosted multi-region tier and no enterprise
  console. That is intentional (own your data, one binary), and it matters
  if you want managed infrastructure.

If a specific comparison here reads as unfair or out of date, open an issue.
These numbers and claims are meant to be checkable against the linked research
and the reproducible harness.
