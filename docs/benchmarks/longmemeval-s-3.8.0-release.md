# LongMemEval-S — 3.8.0 release

3.8.0 adds opt-in retrieval surfaces: an external rerank endpoint, Gemini
decision reranking, and per-project extra search scopes. All of them are off by
default. It also changes text on the way to the index, because the sanitizer
now redacts short-term Bedrock API keys. The run covers all 470 answerable
LongMemEval-S questions in the default zero-LLM FTS mode and with the
in-process local embedder. Both modes ran with the observation stream on and
the reranker off, which are the shipped defaults.

- commit: `32fb41b1eb5cf4ce9d9d9b1dc8424bf2ad1ab9a5`, the 3.8.0 release
  candidate. Only documentation changed between the run and the tagged commit.
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`), the same as 3.7.7
- hardware: AMD Ryzen 9 7950X3D 16-Core Processor (32 threads), with nothing
  else running locally. The full CI matrix ran on GitHub's runners.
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

- run dirs: `evals/runs/2026-12-22T15-10-39-359610225Z-retrieval` (FTS) and
  `evals/runs/2026-12-22T15-29-02-399962452Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 20 ms | 162 ms | 522.8 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 25 ms | 117 ms | 523.0 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 13 ms | 31 ms | 509.1 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 140 ms | 205 ms | 589.7 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 38 ms | 65 ms | 579.7 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 14 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 22 ms | 114 ms | 522.6 |

Ingest: 278,787 items in 1,403 requests, 42 items/s per question stream; per
question p50/p95 13,913/15,815 ms; run wall clock 1,101.7 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.766 | 0.900 | 0.943 | 0.979 | 0.876 | 0.942 | 93 ms | 354 ms | 524.0 |
| knowledge-update | 72 | 0.819 | 0.958 | 0.986 | 1.000 | 0.938 | 0.986 | 109 ms | 233 ms | 519.7 |
| multi-session | 121 | 0.835 | 0.942 | 0.975 | 0.992 | 0.838 | 0.916 | 79 ms | 114 ms | 507.7 |
| single-session-assistant | 56 | 0.839 | 0.857 | 0.893 | 0.929 | 0.893 | 0.929 | 333 ms | 428 ms | 584.7 |
| single-session-preference | 30 | 0.400 | 0.767 | 0.867 | 1.000 | 0.867 | 1.000 | 115 ms | 173 ms | 578.8 |
| single-session-user | 64 | 0.766 | 0.938 | 0.969 | 0.984 | 0.969 | 0.984 | 63 ms | 77 ms | 485.4 |
| temporal-reasoning | 127 | 0.724 | 0.858 | 0.913 | 0.969 | 0.824 | 0.913 | 99 ms | 242 ms | 521.6 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,403 requests, 29 items/s per question stream; per question
p50/p95 19,740/26,795 ms; run wall clock 1,639.3 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.7.7

FTS accuracy is identical to 3.7.7 in every slice and at every cutoff. Query
latency stayed at 20 ms p50 and moved from 163 to 162 ms at p95. Mean context
went from 523.1 to 522.8 tokens, and ingest stayed at 42 items/s.

Local embeddings, change from 3.7.7:

| slice | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 |
|---|---|---|---|---|---|---|
| overall | +0.011 | −0.009 | +0.003 | +0.005 | +0.001 | +0.004 |
| knowledge-update | +0.013 | −0.014 | 0 | 0 | −0.006 | +0.007 |
| multi-session | +0.033 | −0.017 | 0 | +0.009 | 0 | +0.003 |
| single-session-assistant | 0 | −0.018 | +0.018 | −0.017 | +0.018 | −0.017 |
| single-session-preference | 0 | −0.033 | 0 | +0.067 | 0 | +0.067 |
| single-session-user | 0 | +0.016 | 0 | 0 | 0 | 0 |
| temporal-reasoning | 0 | 0 | 0 | 0 | 0 | +0.001 |

Local `hit@5`, `hit@10` and both recall figures are within run-to-run noise
(about ±0.005 overall) or slightly up. Two overall moves fall just outside that
band and point in opposite directions. `hit@1` rose by five questions (0.755 to
0.766), and `hit@3` fell by four (0.909 to 0.900). Neither shows up at `hit@5`,
so the evidence is changing places inside the top three, not leaving the top
five. Every slice move is within the usual ±0.02 to ±0.03, apart from two
1-question changes on small slices: single-session-preference (`hit@10`
+0.067, 2 of 30) and multi-session `hit@1` (+0.033, 4 of 121).

Local query latency is unchanged at p50 (95 to 93 ms), but p95 rose from 312
to 354 ms, mostly in single-session-assistant (p95 380 to 428 ms). The
rerankers are off in this run. 3.8.0 does change the store reader (extra
search scopes among other query paths) and the embedding setup, so a code cause
is not ruled out. The same run also shows host variance: per question ingest
p95 rose from 22,758 to 26,795 ms while p50 fell. The p95 move is tracked for
3.9 in #3143, where a cached rerun of both builds can separate the two. Ingest
throughput stayed at 29 items/s, and mean context went from 524.2 to 524.0
tokens.
