# LongMemEval-S — 3.7.0 release

3.7.0 reworks the store reader and the pages retrieval reads again (the
`tool_result` trust-class demotion that lands by default, an opt-in local
cross-encoder reranker that stays off here, retrieval tuning, and a larger
`reader.rs`), so it re-runs the release retrieval benchmark. It covers all 470
answerable LongMemEval-S questions in the default zero-LLM FTS mode and with the
in-process local embedder, both with the observation stream on and the reranker
off (the shipped defaults).

- commit: `214180fd874ffc4980a0645bde19a4a86c5ac94e`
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

- run dirs: `evals/runs/2026-12-02T22-28-38-59844134Z-retrieval` (FTS) and
  `evals/runs/2026-12-02T22-47-12-647224859Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 24 ms | 184 ms | 522.7 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 32 ms | 129 ms | 523.0 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 15 ms | 38 ms | 509.1 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 160 ms | 224 ms | 588.6 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 40 ms | 71 ms | 579.7 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 14 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 27 ms | 118 ms | 522.6 |

Ingest: 278,946 items in 1,403 requests, 42 items/s per question stream; per
question p50/p95 14,045/15,847 ms; run wall clock 1,112.6 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.766 | 0.904 | 0.945 | 0.972 | 0.880 | 0.937 | 223 ms | 516 ms | 524.2 |
| knowledge-update | 72 | 0.819 | 0.986 | 1.000 | 1.000 | 0.951 | 0.986 | 285 ms | 432 ms | 519.4 |
| multi-session | 121 | 0.826 | 0.950 | 0.975 | 0.983 | 0.844 | 0.909 | 170 ms | 221 ms | 508.0 |
| single-session-assistant | 56 | 0.839 | 0.875 | 0.893 | 0.929 | 0.893 | 0.929 | 484 ms | 635 ms | 585.6 |
| single-session-preference | 30 | 0.433 | 0.767 | 0.900 | 0.933 | 0.900 | 0.933 | 219 ms | 276 ms | 580.9 |
| single-session-user | 64 | 0.766 | 0.922 | 0.969 | 0.984 | 0.969 | 0.984 | 94 ms | 123 ms | 485.1 |
| temporal-reasoning | 127 | 0.724 | 0.850 | 0.906 | 0.969 | 0.819 | 0.917 | 248 ms | 390 ms | 521.7 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,946 items in 1,403 requests, 28 items/s per question stream; per question
p50/p95 20,910/24,308 ms; run wall clock 1,678.5 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.5.0

No retrieval regression.

| mode | metric | 3.5.0 | 3.7.0 | Δ |
|---|---|---|---|---|
| FTS | hit@1 | 0.851 | 0.851 | 0 |
| FTS | hit@5 | 0.953 | 0.953 | 0 |
| FTS | hit@10 | 0.970 | 0.970 | 0 |
| FTS | recall@5 | 0.894 | 0.894 | 0 |
| local | hit@1 | 0.753 | 0.766 | +0.013 |
| local | hit@5 | 0.940 | 0.945 | +0.005 |
| local | hit@10 | 0.970 | 0.972 | +0.002 |
| local | recall@5 | 0.873 | 0.880 | +0.007 |

FTS is unchanged question for question. Local rises by a handful of questions at
every k, with `hit@1` up seven questions (0.753 to 0.766) and `hit@5` up one
(0.940 to 0.945) — above the ±0.005 overall, ±0.02–0.03 small-slice run-to-run
noise for `hit@1`, at the edge of it for `hit@5`. The default `tool_result`
demotion and reader changes did not cost retrieval quality.
