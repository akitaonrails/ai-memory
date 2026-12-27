# LongMemEval-S — 3.8.4 release

3.8.4 is a fix release. Since 3.8.2 (the last published run; 3.8.3 shipped
without one) these changes reach code the benchmark exercises:

- #3258: excerpts for queries over 12 words keep `snippet()`'s token budget again.
- #3274: the observation stream fetches and refills excerpts differently.
- #3281: FTS5 `NEAR` with a column filter.
- #3319: the default session read orders by end time.
- Several sanitizer changes on the capture path (#3279, #3288, #3290, #3304) and
  page-path credential checks in consolidation (#3299, #3304).

Embeddings and the ranking formula did not change. The run covers all 470
answerable LongMemEval-S questions in the default zero-LLM FTS mode and with the
in-process local embedder, both with the observation stream on and the reranker
off, which are the shipped defaults.

- commit: `24e7e530eda0de3d43f074a70299aa71b1a61a5a`, the tagged 3.8.4 commit
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`), the same as 3.8.2
- hardware: AMD Ryzen 9 7950X3D 16-Core Processor (32 threads), with no other
  local builds running. The full CI matrix ran on GitHub's runners.
- commands: the same as 3.8.2, after building `ai-memory` and `ai-memory-eval`
  in release mode:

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

- run dirs: `evals/runs/2026-12-27T16-34-22-703464664Z-retrieval` (FTS) and
  `evals/runs/2026-12-27T16-52-04-886905167Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 22 ms | 185 ms | 527.9 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 30 ms | 133 ms | 522.9 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 15 ms | 41 ms | 509.9 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 166 ms | 227 ms | 618.8 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 45 ms | 74 ms | 593.6 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 13 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 26 ms | 127 ms | 524.6 |

Ingest: 278,787 items in 1,403 requests, 44 items/s per question stream; per
question p50/p95 13,401/15,035 ms; run wall clock 1,060.8 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.760 | 0.900 | 0.945 | 0.974 | 0.881 | 0.938 | 103 ms | 340 ms | 529.6 |
| knowledge-update | 72 | 0.806 | 0.986 | 1.000 | 1.000 | 0.951 | 0.979 | 113 ms | 268 ms | 518.5 |
| multi-session | 121 | 0.835 | 0.950 | 0.975 | 0.983 | 0.838 | 0.916 | 87 ms | 127 ms | 508.8 |
| single-session-assistant | 56 | 0.839 | 0.875 | 0.893 | 0.929 | 0.893 | 0.929 | 325 ms | 411 ms | 618.7 |
| single-session-preference | 30 | 0.400 | 0.800 | 0.900 | 0.967 | 0.900 | 0.967 | 133 ms | 199 ms | 597.4 |
| single-session-user | 64 | 0.750 | 0.891 | 0.969 | 0.984 | 0.969 | 0.984 | 73 ms | 90 ms | 484.5 |
| temporal-reasoning | 127 | 0.717 | 0.843 | 0.906 | 0.969 | 0.829 | 0.911 | 109 ms | 249 ms | 523.0 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,403 requests, 28 items/s per question stream; per question
p50/p95 20,979/23,737 ms; run wall clock 1,669.5 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.8.2

FTS accuracy is identical to 3.8.2 in every slice and at every cutoff. The
context growth that 3.8.2 recorded is gone: mean context fell from 576.2 to
527.9 tokens (3.8.1: 522.7), single-session-assistant from 789.8 to 618.8 and
single-session-preference from 694.9 to 593.6. Query latency went from 27 to
22 ms at p50 and from 216 to 185 ms at p95 (3.8.1: 21 and 184), and
single-session-assistant's p95 from 489 to 227 ms. That is #3258's fix, which
was the open item from the 3.8.2 run. FTS ingest went from 42 to 44 items/s.

Local embeddings, change from 3.8.2:

| slice | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 |
|---|---|---|---|---|---|---|
| overall | −0.006 | −0.002 | +0.005 | 0 | +0.008 | −0.002 |
| knowledge-update | −0.027 | +0.014 | +0.014 | 0 | +0.013 | −0.007 |
| multi-session | +0.017 | −0.009 | 0 | −0.009 | +0.004 | −0.003 |
| single-session-assistant | 0 | +0.018 | 0 | +0.018 | 0 | +0.018 |
| single-session-preference | 0 | 0 | +0.033 | −0.033 | +0.033 | −0.033 |
| single-session-user | −0.031 | 0 | 0 | 0 | 0 | 0 |
| temporal-reasoning | −0.007 | −0.015 | 0 | +0.008 | +0.011 | +0.002 |

The overall figures are within run-to-run noise (about ±0.005; recall@5's
+0.008 is just past it, in the good direction). Each slice move is one or two
questions and they point both ways. The largest, hit@1 in single-session-user
and knowledge-update, is two questions each, inside the ±0.02–0.03 band small
slices show between runs. Mean context fell from 578.2 to 529.6 tokens, the
same #3258 effect as FTS, and query p50 from 129 to 103 ms.

Local ingest rose from 18 to 28 items/s and the run took 1,670 s instead of
2,655 s. No embedder change landed between the two, which supports the 3.8.2
note that the earlier drop was host variance in the CPU-bound embedding step.
