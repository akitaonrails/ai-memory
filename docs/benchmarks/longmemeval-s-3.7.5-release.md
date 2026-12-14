# LongMemEval-S — 3.7.5 release

3.7.5 changes lexical search: unspaced CJK queries now also match overlapping
bigram `OR` terms (#2817), FTS5 `NEAR(...)` groups pass through intact (#2840),
and the observation stream drops `Delegated task` titles. It also changes the
harness itself: each haystack session is replayed once per question
(e0acdc64c), so ingest now sends 278,787 items instead of 278,946. The run
covers all 470 answerable LongMemEval-S questions in the default zero-LLM FTS
mode and with the in-process local embedder, both with the observation stream
on and the reranker off (the shipped defaults).

- commit: `0d44459222d8fbcedc5ac0f05ab61aeddc639b22`. The tagged commit differs
  from it only by reverting a web-renderer link change (#2839) that
  retrieval never calls.
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`)
- hardware: AMD Ryzen 9 7950X3D 16-Core Processor (32 threads)
- commands, after building `ai-memory` and `ai-memory-eval` in release mode:

  ```bash
  ai-memory-eval retrieval \
    --server-bin target/release/ai-memory \
    --concurrency 6 --http-timeout-secs 900 \
    --server-env AI_MEMORY_RETRIEVAL__OBSERVATION_STREAM=true \
    --server-env AI_MEMORY_EVAL_SKIP_WIKI_CHECKPOINTS=1

  ai-memory-eval retrieval \
    --server-bin target/release/ai-memory \
    --concurrency 6 --http-timeout-secs 900 \
    --embeddings local --no-embedding-cache \
    --server-env AI_MEMORY_RETRIEVAL__OBSERVATION_STREAM=true \
    --server-env AI_MEMORY_EVAL_SKIP_WIKI_CHECKPOINTS=1
  ```

- run dirs: `evals/runs/2026-12-12T14-23-31-351859621Z-retrieval` (FTS) and
  `evals/runs/2026-12-12T14-41-45-429860988Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 19 ms | 160 ms | 522.7 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 24 ms | 118 ms | 523.0 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 13 ms | 35 ms | 509.1 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 136 ms | 204 ms | 588.6 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 37 ms | 70 ms | 579.7 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 12 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 22 ms | 112 ms | 522.6 |

Ingest: 278,787 items in 1,403 requests, 43 items/s per question stream; per
question p50/p95 13,827/15,366 ms; run wall clock 1,092.8 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.753 | 0.900 | 0.943 | 0.974 | 0.876 | 0.937 | 98 ms | 336 ms | 524.1 |
| knowledge-update | 72 | 0.806 | 0.986 | 0.986 | 1.000 | 0.944 | 0.979 | 119 ms | 315 ms | 518.4 |
| multi-session | 121 | 0.826 | 0.959 | 0.975 | 0.983 | 0.838 | 0.907 | 82 ms | 118 ms | 508.4 |
| single-session-assistant | 56 | 0.821 | 0.857 | 0.893 | 0.929 | 0.893 | 0.929 | 293 ms | 402 ms | 584.5 |
| single-session-preference | 30 | 0.400 | 0.800 | 0.900 | 0.967 | 0.900 | 0.967 | 120 ms | 169 ms | 579.8 |
| single-session-user | 64 | 0.750 | 0.906 | 0.969 | 0.984 | 0.969 | 0.984 | 68 ms | 101 ms | 486.2 |
| temporal-reasoning | 127 | 0.709 | 0.835 | 0.906 | 0.969 | 0.815 | 0.914 | 108 ms | 240 ms | 521.7 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,403 requests, 28 items/s per question stream; per question
p50/p95 20,222/27,602 ms; run wall
clock 1,674.6 s; 0 documents over 16 KiB; 0/470 answered from the
raw-observation fallback.

## Comparison with 3.7.0

FTS accuracy is identical to 3.7.0 in every slice, and query latency fell
(p50 24 to 19 ms, p95 184 to 160 ms).

| mode | metric | 3.7.0 | 3.7.5 | Δ |
|---|---|---|---|---|
| FTS | hit@1 | 0.851 | 0.851 | 0 |
| FTS | hit@5 | 0.953 | 0.953 | 0 |
| FTS | hit@10 | 0.970 | 0.970 | 0 |
| FTS | recall@5 | 0.894 | 0.894 | 0 |
| local | hit@1 | 0.766 | 0.753 | −0.013 |
| local | hit@5 | 0.945 | 0.943 | −0.002 |
| local | hit@10 | 0.972 | 0.974 | +0.002 |
| local | recall@5 | 0.880 | 0.876 | −0.004 |

Local `hit@5`, `hit@10` and `recall@5` are within run-to-run noise (about
±0.005 overall). Local `hit@1` is slightly outside it, with the largest slice
moves in temporal-reasoning (0.724 to 0.709) and knowledge-update (0.819 to
0.806, `hit@5` 1.000 to 0.986). It is back at the 3.5.0 value (0.753). The
harness's de-duplicated replay changes the ingested corpus, so this run is not
a strict same-input comparison with 3.7.0. The local query latency (p50 223 to
98 ms) and throughput figures come from a quieter host and are not a code
change. The lexical changes in this release only alter queries with unspaced
CJK text or a literal `NEAR(`, which this English dataset does not contain.
