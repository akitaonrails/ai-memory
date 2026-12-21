# LongMemEval-S — 3.7.7 release

3.7.7 has no ranking change. Two of its fixes touch text on the way to the
index: the sanitizer redacts single-quoted secrets whole (#3071), and page titles
are read from every CommonMark `#` heading (#3073). The run covers all 470
answerable LongMemEval-S questions in the default zero-LLM FTS mode and with the
in-process local embedder, both with the observation stream on and the reranker
off (the shipped defaults).

- commit: `4f84ba3c746b9d4bbc2561509b5872798b6da588`. Only documentation changed
  between the run and the tagged commit.
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`), the same as 3.7.6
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

- run dirs: `evals/runs/2026-12-21T12-01-11-782665219Z-retrieval` (FTS) and
  `evals/runs/2026-12-21T12-40-17-439509652Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 20 ms | 163 ms | 523.1 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 26 ms | 115 ms | 523.0 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 13 ms | 33 ms | 509.1 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 140 ms | 198 ms | 588.8 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 42 ms | 73 ms | 579.7 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 14 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 22 ms | 111 ms | 524.0 |

Ingest: 278,787 items in 1,403 requests, 42 items/s per question stream; per
question p50/p95 13,879/15,643 ms; run wall clock 1,099.9 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.755 | 0.909 | 0.940 | 0.974 | 0.875 | 0.938 | 95 ms | 312 ms | 524.2 |
| knowledge-update | 72 | 0.806 | 0.972 | 0.986 | 1.000 | 0.944 | 0.979 | 107 ms | 253 ms | 519.2 |
| multi-session | 121 | 0.802 | 0.959 | 0.975 | 0.983 | 0.838 | 0.913 | 84 ms | 123 ms | 508.3 |
| single-session-assistant | 56 | 0.839 | 0.875 | 0.875 | 0.946 | 0.875 | 0.946 | 289 ms | 380 ms | 585.3 |
| single-session-preference | 30 | 0.400 | 0.800 | 0.867 | 0.933 | 0.867 | 0.933 | 128 ms | 180 ms | 580.4 |
| single-session-user | 64 | 0.766 | 0.922 | 0.969 | 0.984 | 0.969 | 0.984 | 67 ms | 88 ms | 485.8 |
| temporal-reasoning | 127 | 0.724 | 0.858 | 0.913 | 0.969 | 0.824 | 0.912 | 101 ms | 241 ms | 521.4 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,403 requests, 29 items/s per question stream; per question
p50/p95 20,205/22,758 ms; run wall clock 1,605.1 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.7.6

FTS accuracy is identical to 3.7.6 in every slice and at every cutoff. Query
latency moved from 19 to 20 ms at p50 and from 162 to 163 ms at p95, mean context
from 522.7 to 523.1 tokens, and ingest stayed at 42 items/s.

Local embeddings, change from 3.7.6:

| slice | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 |
|---|---|---|---|---|---|---|
| overall | −0.002 | 0 | 0 | 0 | 0 | −0.001 |
| knowledge-update | −0.027 | −0.014 | 0 | 0 | 0 | 0 |
| multi-session | +0.009 | +0.017 | 0 | −0.009 | −0.001 | −0.010 |
| single-session-assistant | 0 | 0 | −0.018 | +0.035 | −0.018 | +0.035 |
| single-session-preference | 0 | 0 | −0.066 | −0.034 | −0.066 | −0.034 |
| single-session-user | −0.015 | −0.016 | 0 | 0 | 0 | 0 |
| temporal-reasoning | +0.007 | 0 | +0.023 | 0 | +0.025 | −0.002 |

Every overall local figure is within run-to-run noise (about ±0.005). In the
slices, where noise is about ±0.02 to ±0.03, the largest drop is
single-session-preference `hit@5` (0.933 to 0.867). That is outside the usual
range, but it is 2 of 30 questions, and the slice scored 0.900 in 3.7.5.
Local query latency moved from 93 to 95 ms at p50 and from 306 to 312 ms at p95,
mean context from 523.8 to 524.2 tokens, and ingest from 30 to 29 items/s.
