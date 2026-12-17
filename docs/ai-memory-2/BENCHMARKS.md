# AI-Memory 2.0 evaluation baseline

These results validate the test path on a tiny synthetic corpus, not production
recall, a performance commitment, or multi-user security. The measured code
was `6c8fcc2`, including the service change in `509c6cc`. The subsequent
`e0ce879` change adds test coverage only; there is no runtime change.

## Reproduce

From the repository root, with Rust 1.95.0 and Python 3.10+:

```sh
cargo +1.95.0 build --locked -p ai-memory-cli --bin ai-memory
python3 -B -m unittest discover -s evals/scoped_retrieval -v
python3 -B evals/scoped_retrieval/smoke.py --binary target/debug/ai-memory
cargo +1.95.0 test --locked -p ai-memory-web --lib
```

The smoke launcher creates a fresh temporary HOME, config and data directory,
starts the actual CLI server on loopback, disables embeddings, leaves
reranking and remote models off, and uses synthetic pages in a target and
sibling project. Two positive cases and one sibling-only negative case are each
requested once followed by 20 repetitions (63 requests per run). Timings include
HTTP transport and response reading, not JSON decoding. Repeating the same query
is not proof of cache hits, and the first query is not a guaranteed cold run.

| Measure | Run A | Run B |
| --- | ---: | ---: |
| Recall@5 / Recall@10 / MRR@10 (2 positive queries) | 1 / 1 / 1 | 1 / 1 / 1 |
| False-positive responses for sibling-only query | 0/21 | 0/21 |
| Duplicate positive hits, initial requests | 0 | 0 |
| Repeated-request nearest-rank P95 | 14.672 ms | 6.807 ms |
| Opt-in settled briefing contract | Pass | Pass |

Both runs used the same small, local lexical corpus in the cloud. Variability
between them is itself a warning against interpreting these measurements as
a service-level target. The single credential tests query scope; the separate
Rust route tests cover request behavior and authorization. The full web crate
library suite passed: **369 tests, 0 failed**. This is not a full workspace
test claim.

## Gates for comparisons

- Freeze a larger, held-out, explicitly authorized dataset with expected page
  references, including bilingual, sibling-only and easy/hard cases. Keep
  training material and test labels separate. Log commit, configuration,
  hardware, data/fixture digest and sample counts, not corpus bodies or secrets.
- Establish the zero-LLM baseline before testing opt-in local embeddings or
  reranking. Compare paired Recall@5/10 and MRR, then latency distributions and
  context bytes/tokens. Count lexical negatives separately; semantic nearest
  neighbors need their own labels and abstention policy.
- Measure cold startup and warmed latency separately, with more samples,
  controlled indexing/model readiness and recorded load. Measure on the
  target 16 GB hardware before setting deployment thresholds.
- Treat any unauthorized cross-project response as blocking. Check with
  separate scoped credentials; add restart, retry, duplicate replay and backup
  restore tests before multi-device writes or migration. A search smoke test
  does not demonstrate recovery, concurrency capacity, token savings, or
  absence of lost acknowledged writes.

For fixture semantics see the [scoped retrieval tool](../../evals/scoped_retrieval/README.md).

## Wider frozen lexical evaluation

Run `python3 -B evals/scoped_retrieval/lexical_compare.py --binary target/debug/ai-memory`
against the CLI build above. This Phase 2 evaluation-only slice uses 16 synthetic
target pages, 2 sibling pages, 18 fixed queries, and 5 repeats after each initial
request (108 requests per arm). Fixture SHA-256:
`d3a35b15fade63d6665da8b992f3e1f52cc41f0eecf404639864c35b18d66454`.

| Subset | Cases | Raw recall@5 / @10 | Trimmed recall@5 / @10 | Raw / trimmed MRR@10 |
| --- | ---: | ---: | ---: | ---: |
| All positive | 15 | .833 / .833 | .833 / .833 | .833 / .833 |
| Exact | 6 | 1 / 1 | 1 / 1 | 1 / 1 |
| Verbose | 4 | .875 / .875 | .875 / .875 | 1 / 1 |
| Degraded | 5 | .60 / .60 | .60 / .60 | .50 / .50 |

The degraded typo and synonym-only paraphrase each had zero relevant hits.
Both arms returned in-scope distractors for the same intentionally ambiguous
negative query, on all six attempts: **6/18 negative requests** per arm.
Sibling-only and unrelated sentinel queries returned no hits, and the evaluator
would abort on a returned foreign scope. This does not replace multi-user
authorization tests. A negative flag describes gold relevance rather than
pretending lexical search has an abstention contract.

Trimming did not improve any measured quality score, so it is not enabled in
production. This run does not establish whether other rewrites or rerankers
help. Fresh server processes isolate the arms, but seeding and health checks
already happened before the first retrieval, and OS caches were not reset.
First-request latency is therefore not a cold-cache result; do not infer a
latency improvement from the single fixed arm order. For cold-cache timing,
define which caches are cold, seed a persistent snapshot beforehand, start
independent controlled cold runs, and time initialization separately from the
first accepted query.
