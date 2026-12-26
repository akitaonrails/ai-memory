# LongMemEval-S — 3.7.6 release

3.7.6 has no ranking change aimed at this benchmark. The retrieval fixes in it
order tied versions of a historical page (#2942), drop hybrid hits whose page
row has disappeared, match `path_prefix` literally (#2913), and change how
session titles are derived from prompts. The run covers all 470 answerable
LongMemEval-S questions in the default zero-LLM FTS mode and with the
in-process local embedder, both with the observation stream on and the
reranker off (the shipped defaults).

- commit: `408e0c38965ec2e5e94447de89dcad68345d4eff`. The tagged commit adds
  this report and a fix for two writers creating the same wiki directory
  (#3077). No query or ranking code changed after the run.
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`), the same as 3.7.5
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

- run dirs: `evals/runs/2026-12-21T01-47-56-382012174Z-retrieval` (FTS) and
  `evals/runs/2026-12-21T02-06-38-985467275Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 19 ms | 162 ms | 522.7 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 25 ms | 119 ms | 523.0 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 13 ms | 34 ms | 509.1 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 139 ms | 205 ms | 588.8 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 36 ms | 71 ms | 579.7 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 13 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 23 ms | 118 ms | 522.6 |

Ingest: 278,787 items in 1,719 requests, 42 items/s per question stream; per
question p50/p95 13,878/16,010 ms; run wall clock 1,121.3 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback. The harness sends
again any items the server did not accept, so the request count varies between
runs.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.757 | 0.909 | 0.940 | 0.974 | 0.875 | 0.939 | 93 ms | 306 ms | 523.8 |
| knowledge-update | 72 | 0.833 | 0.986 | 0.986 | 1.000 | 0.944 | 0.979 | 103 ms | 253 ms | 519.7 |
| multi-session | 121 | 0.793 | 0.942 | 0.975 | 0.992 | 0.839 | 0.923 | 79 ms | 114 ms | 507.4 |
| single-session-assistant | 56 | 0.839 | 0.875 | 0.893 | 0.911 | 0.893 | 0.911 | 269 ms | 372 ms | 583.3 |
| single-session-preference | 30 | 0.400 | 0.800 | 0.933 | 0.967 | 0.933 | 0.967 | 122 ms | 172 ms | 579.9 |
| single-session-user | 64 | 0.781 | 0.938 | 0.969 | 0.984 | 0.969 | 0.984 | 63 ms | 80 ms | 485.7 |
| temporal-reasoning | 127 | 0.717 | 0.858 | 0.890 | 0.969 | 0.799 | 0.914 | 101 ms | 230 ms | 521.3 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,403 requests, 30 items/s per question stream; per question
p50/p95 19,486/21,930 ms; run wall clock 1,549.1 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.7.5

FTS accuracy is identical to 3.7.5 in every slice and at every cutoff. Query
latency is unchanged at p50 (19 ms) and moved from 160 to 162 ms at p95. Mean
context is unchanged at 522.7 tokens, and ingest moved from 43 to 42 items/s.

Local embeddings, change from 3.7.5:

| slice | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 |
|---|---|---|---|---|---|---|
| overall | +0.004 | +0.009 | −0.003 | 0 | −0.001 | +0.002 |
| knowledge-update | +0.027 | 0 | 0 | 0 | 0 | 0 |
| multi-session | −0.033 | −0.017 | 0 | +0.009 | +0.001 | +0.016 |
| single-session-assistant | +0.018 | +0.018 | 0 | −0.018 | 0 | −0.018 |
| single-session-preference | 0 | 0 | +0.033 | 0 | +0.033 | 0 |
| single-session-user | +0.031 | +0.032 | 0 | 0 | 0 | 0 |
| temporal-reasoning | +0.008 | +0.023 | −0.016 | 0 | −0.016 | 0 |

Every overall local figure except `hit@3` is within run-to-run noise (about
±0.005); `hit@3` rose by 0.009. In the slices, where noise is about ±0.02 to
±0.03, the largest drop is multi-session `hit@1` (0.826 to 0.793, 4 of 121
questions), just outside that range, while its `hit@5` is unchanged and its
`hit@10` rose. Local query latency moved from 98 to 93 ms at p50 and from 336 to 306 ms at p95, mean
context from 524.1 to 523.8 tokens, and ingest from 28 to 30 items/s.
