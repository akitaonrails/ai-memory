# LongMemEval-S — 3.8.1 release

3.8.1 is a fix release. Several fixes reach code the benchmark exercises: the
store reader's page descriptor (#3167), consolidation output (#3150, #3158,
#3159, #3169) and the evals harness (#3136, #3149). Ranking and embeddings did
not change. The run covers all 470 answerable LongMemEval-S questions in the
default zero-LLM FTS mode and with the in-process local embedder. Both modes
ran with the observation stream on and the reranker off, which are the shipped
defaults.

- commit: `2097f2859e07f2efb29f12cc4724a1064a41299c`, the first 3.8.1 release
  candidate. The fixes merged after it (#3172 to #3201) change no code this
  run exercises: ranking, embeddings, capture and the evals harness are
  untouched, and the only store reader change serves the LLM session-page job,
  which the retrieval harness does not run. These numbers stand for the tagged
  commit.
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`), the same as 3.8.0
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

- run dirs: `evals/runs/2026-12-23T12-30-32-366483626Z-retrieval` (FTS) and
  `evals/runs/2026-12-23T12-49-03-112340495Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 21 ms | 184 ms | 522.7 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 27 ms | 122 ms | 523.0 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 16 ms | 41 ms | 509.1 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 159 ms | 244 ms | 588.6 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 46 ms | 85 ms | 579.7 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 13 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 24 ms | 117 ms | 522.6 |

Ingest: 278,787 items in 1,403 requests, 42 items/s per question stream; per
question p50/p95 13,945/15,955 ms; run wall clock 1,109.2 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.766 | 0.902 | 0.943 | 0.977 | 0.875 | 0.939 | 107 ms | 356 ms | 524.0 |
| knowledge-update | 72 | 0.819 | 0.986 | 0.986 | 1.000 | 0.944 | 0.986 | 127 ms | 280 ms | 519.5 |
| multi-session | 121 | 0.835 | 0.950 | 0.975 | 0.992 | 0.838 | 0.913 | 87 ms | 127 ms | 507.7 |
| single-session-assistant | 56 | 0.839 | 0.857 | 0.893 | 0.946 | 0.893 | 0.946 | 315 ms | 420 ms | 586.5 |
| single-session-preference | 30 | 0.400 | 0.800 | 0.900 | 0.933 | 0.900 | 0.933 | 123 ms | 183 ms | 580.0 |
| single-session-user | 64 | 0.766 | 0.891 | 0.969 | 0.984 | 0.969 | 0.984 | 75 ms | 108 ms | 484.7 |
| temporal-reasoning | 127 | 0.724 | 0.858 | 0.906 | 0.969 | 0.810 | 0.912 | 116 ms | 272 ms | 521.0 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,403 requests, 25 items/s per question stream; per question
p50/p95 22,263/30,193 ms; run wall clock 1,854.2 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.8.0

FTS accuracy is identical to 3.8.0 in every slice and at every cutoff, and mean
context moved from 522.8 to 522.7 tokens. Ingest stayed at 42 items/s. Query
latency moved from 20 to 21 ms at p50 and from 162 to 184 ms at p95; the p95
rise sits mostly in single-session-assistant (205 to 244 ms) and multi-session
(31 to 41 ms).

Local embeddings, change from 3.8.0:

| slice | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 |
|---|---|---|---|---|---|---|
| overall | 0 | +0.002 | 0 | −0.002 | −0.001 | −0.003 |
| knowledge-update | 0 | +0.028 | 0 | 0 | +0.006 | 0 |
| multi-session | 0 | +0.008 | 0 | 0 | 0 | −0.003 |
| single-session-assistant | 0 | 0 | 0 | +0.017 | 0 | +0.017 |
| single-session-preference | 0 | +0.033 | +0.033 | −0.067 | +0.033 | −0.067 |
| single-session-user | 0 | −0.047 | 0 | 0 | 0 | 0 |
| temporal-reasoning | 0 | 0 | −0.007 | 0 | −0.014 | −0.001 |

Every overall figure is within run-to-run noise (about ±0.005). The slice moves
are one to three questions each, inside the ±0.02–0.03 band small slices show
between runs, and they point both ways.

Local latency and ingest moved more. Query p50 rose from 93 to 107 ms and p95
from 354 to 356 ms, ingest fell from 29 to 25 items/s, and the run took 1,854 s
instead of 1,639 s. Nothing in this release changes the embedder, the vector
stream or ranking, and the FTS ingest of the same corpus did not slow down, so
the CPU-bound embedding leg is the likely place the difference comes from
rather than the code. The earlier local p95 rise is tracked in
[#3143](https://github.com/akitaonrails/ai-memory/issues/3143), and these numbers
are recorded there for the next release's check.
