# AI-Memory 2.0: scoped retrieval baseline

This Phase 0 tool measures the existing authenticated project-scoped search,
not a second index or a replacement server. It makes only read requests and
never prints search results or tokens. Scope names in the fixture should be
canonical (not aliases); a mismatched result stops the run.

## Run the isolated smoke test

Provide a locally built ai-memory CLI. This launcher starts a loopback
server on a fresh temporary data directory, disables embeddings, seeds
only the synthetic pages below via the native writer, runs the baseline,
and stops the process. It never uses an existing server or data directory.

```sh
python3 -B evals/scoped_retrieval/smoke.py --binary target/debug/ai-memory
```

Use the manual workflow below to test a separate staging installation.

## Reproduce in staging

1. Run an isolated ai-memory instance with a **new temporary data directory**
   and no production hooks, data, or cloud providers. Disable embeddings
   (`embedding_provider = "none"`) and leave the reranker unset for a lexical
   baseline. Repeat separately with each local embedding/reranking configuration
   you want to compare.
2. Create a project named `retrieval-baseline` in workspace `default` and use
   the normal supported page writer to seed:
   - `decisions/queue.md`: “Hàng đợi đồng bộ sử dụng idempotency keys.”
   - `failures/fts.md`: “BM25 benchmark fixtures must contain indexed text.”
   Place a similarly worded distractor page in another project with the exact
   unique marker `siblingonlyguardzebra`. That marker must be absent from the
   target project; the negative case must return no results. Use a read-only scoped credential
   if the staging install requires a token.
3. Invoke from the repo root (Python 3.10+, standard library only):

   ```sh
   python3 evals/scoped_retrieval/benchmark.py \
     --api-base http://127.0.0.1:8080/api/v1 \
     --fixture evals/scoped_retrieval/cases.json --repeats 20
   python3 -B -m unittest discover -s evals/scoped_retrieval -v
   ```

   If needed, inject `AI_MEMORY_BENCH_TOKEN` via a trusted environment rather
   than putting the token into a command line or fixture. The default API base
   is for local staging; non-loopback HTTP and redirects are rejected. The
   command does not reset caches or index data. No release workflow is enabled.

The report contains nearest-rank P50/P95/P99 for first and repeated requests
(including HTTP transport and response reading, excluding JSON decoding),
macro-average Recall@5/10 and MRR@10 on positive cases, and first-request
duplicate result count on those cases. A fixture case can declare
`"expected_empty": true` instead of providing relevant paths. Any nonempty
response for that case is a false positive. Negative cases are excluded from
Recall/MRR and their false-positive rate includes every initial and repeated
request. Negative cases are appropriate for a controlled lexical corpus;
hybrid search may legitimately return neighbors for a term absent from the
corpus, so relabel or separate those configurations before comparing.
First-per-case is **not** a proven cold-cache measurement. A true cold run
requires a separately restarted staging server and controlled cache setup.
Do not use the included three-query smoke fixture to claim production
performance or multilingual recall. A larger frozen fixture with held-out
labels and more repetitions is needed for useful percentile comparisons.
Record the commit, config, runner hardware, fixture hash, and samples per
phase with any reported numbers. The client-side scope check is not proof of
server authorization; test scoped and denied credentials independently.

## Implementation checkpoint

- **Phase 0 done in this slice:** map the existing wiki, scope, and search
  paths to a repeatable measurement entry point; test the tool over loopback
  with synthetic JSON. Measure the real 16 GB mini server separately.
- **Phase 1 started:** expose the native evidence-ranked settled briefing to
  HTTP clients as an opt-in. Reuse native briefing, pinned slots and scoped search. Add
  opt-in progressive project context only after authority and byte/token
  budgets have acceptance tests; Markdown memory remains advisory data.
- **Phase 2:** compare retrieval strategies on frozen labels; do not add
  a shared cache before the invalidation/identity design is tested.
- **Phases 3–5:** extend existing typed handoff and local spool, then pilot
  offline replay and evidence-backed reflection without replacing Hindsight.
- **Phases 6–7:** test concurrency, crash recovery, restore and access
  boundaries, then stage migrations only with existing rollout approval.
- Rollback: stop invoking this independent tool or revert this branch.
  No server config, data schema, policy, or migration was changed.

See the [AI-Memory 2.0 capability matrix](../../docs/ai-memory-2/CAPABILITY_MATRIX.md),
[architecture](../../docs/ARCHITECTURE.md),
[frontend API](../../docs/frontend-api.md), and [data handling](../../DATA_HANDLING.md)
for the existing contracts this tool relies on.

## Wider frozen lexical comparison

```sh
python3 -B evals/scoped_retrieval/lexical_compare.py --binary target/debug/ai-memory
```

This runs native project-scoped lexical search twice, once with the original
query and once with a narrow deterministic removal of three conversational
prefixes. Each arm uses a fresh temporary server and re-seeds the same
synthetic corpus. Results include the frozen fixture digest, aggregate and
group recall/rank, and per-case scores without page bodies. This is an
evaluation only: it changes neither the server's retrieval nor its defaults.
See [measured results and caveats](../../docs/ai-memory-2/BENCHMARKS.md#wider-frozen-lexical-evaluation).
