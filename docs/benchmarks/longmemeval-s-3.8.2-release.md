# LongMemEval-S — 3.8.2 release

3.8.2 is a fix release, and several of its fixes reach code the benchmark
exercises. Search query parsing changed for spaced `title:`/`body:` filters
(#3222) and for `NOT(`/`AND(` next to a parenthesis (#3230). Search excerpts
for queries over 12 words now start at the first body match instead of the
best-scoring `snippet()` window (#3229). The link scanner reads labelled table
wikilinks (#3204), session titles get a suffix on a UUIDv7 prefix collision
(#3245), and session-scoped observation reads name their index (#3248).
Embeddings and the ranking formula did not change. The run covers all 470
answerable LongMemEval-S questions in the default zero-LLM FTS mode and with
the in-process local embedder. Both modes ran with the observation stream on
and the reranker off, which are the shipped defaults.

- commit: `036405e0cea670296f2143d0cbf8f93e4d692cbc`, the first 3.8.2 release
  candidate. The fixes merged after it (#3250 to #3259) change no code this
  run exercises. Cold-page compaction (#3250) is off by default and the eval
  server never enables it. The harness posts to `/hook/batch` directly, so the
  CLI hook spool (#3256, #3259) is not in its path. #3253 is web-only, the
  importer fixes are a companion, and session pages carry a frontmatter title,
  so #3255's title change does not reach them. These numbers stand for the
  tagged commit.
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`), the same as 3.8.1
- hardware: AMD Ryzen 9 7950X3D 16-Core Processor (32 threads), with no other
  local builds running. The full CI matrix ran on GitHub's runners.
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

- run dirs: `evals/runs/2026-12-24T20-38-48-770537291Z-retrieval` (FTS) and
  `evals/runs/2026-12-24T20-57-23-861591984Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 27 ms | 216 ms | 576.2 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 33 ms | 138 ms | 538.5 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 18 ms | 50 ms | 522.4 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 202 ms | 489 ms | 789.8 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 51 ms | 97 ms | 694.9 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 7 ms | 15 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 29 ms | 140 ms | 583.2 |

Ingest: 278,787 items in 1,403 requests, 42 items/s per question stream; per
question p50/p95 13,931/16,500 ms; run wall clock 1,113.7 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.766 | 0.902 | 0.940 | 0.974 | 0.873 | 0.940 | 129 ms | 361 ms | 578.2 |
| knowledge-update | 72 | 0.833 | 0.972 | 0.986 | 1.000 | 0.938 | 0.986 | 138 ms | 284 ms | 535.4 |
| multi-session | 121 | 0.818 | 0.959 | 0.975 | 0.992 | 0.834 | 0.919 | 116 ms | 161 ms | 521.6 |
| single-session-assistant | 56 | 0.839 | 0.857 | 0.893 | 0.911 | 0.893 | 0.911 | 338 ms | 433 ms | 789.4 |
| single-session-preference | 30 | 0.400 | 0.800 | 0.867 | 1.000 | 0.867 | 1.000 | 169 ms | 357 ms | 697.4 |
| single-session-user | 64 | 0.781 | 0.891 | 0.969 | 0.984 | 0.969 | 0.984 | 100 ms | 123 ms | 485.6 |
| temporal-reasoning | 127 | 0.724 | 0.858 | 0.906 | 0.961 | 0.818 | 0.909 | 138 ms | 290 ms | 581.9 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,404 requests, 18 items/s per question stream; per question
p50/p95 32,645/41,909 ms; run wall clock 2,655.4 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.8.1

FTS accuracy is identical to 3.8.1 in every slice and at every cutoff. The
context an agent receives grew: mean context rose from 522.7 to 576.2 tokens
and the top-five mean from 270.9 to 297.8. The growth follows question length.
single-session-assistant, whose questions are the longest, went from 588.6 to
789.8 tokens and single-session-preference from 579.7 to 694.9, while
single-session-user, whose questions are short, stayed at 463.9. That matches
#3229, which only changes excerpts for queries over 12 words. Query latency rose
from 21 to 27 ms at p50 and from 184 to 216 ms at p95, again most in
single-session-assistant (p95 244 to 489 ms). FTS ingest stayed at 42 items/s.

Local embeddings, change from 3.8.1:

| slice | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 |
|---|---|---|---|---|---|---|
| overall | 0 | 0 | −0.003 | −0.003 | −0.002 | +0.001 |
| knowledge-update | +0.014 | −0.014 | 0 | 0 | −0.006 | 0 |
| multi-session | −0.017 | +0.009 | 0 | 0 | −0.004 | +0.006 |
| single-session-assistant | 0 | 0 | 0 | −0.035 | 0 | −0.035 |
| single-session-preference | 0 | 0 | −0.033 | +0.067 | −0.033 | +0.067 |
| single-session-user | +0.015 | 0 | 0 | 0 | 0 | 0 |
| temporal-reasoning | 0 | 0 | 0 | −0.008 | +0.008 | −0.003 |

Every overall figure is within run-to-run noise (about ±0.005). The slice moves
are one or two questions each and point both ways; single-session-assistant's
hit@10 drop is two of 56 questions, just above the ±0.02–0.03 band small slices
show between runs. Mean context grew from 524.0 to 578.2 tokens, with the same
pattern by question length as FTS. Query p50 rose from 107 to 129 ms and p95
from 356 to 361 ms.

Local ingest fell from 25 to 18 items/s and the run took 2,655 s instead of
1,854 s. FTS ingest of the same corpus did not slow down, and local ingest has
moved this way between releases with no embedder change before (29 to 25 items/s
from 3.8.0 to 3.8.1), so this may be host variance in the CPU-bound embedding
step. The context growth, the FTS latency rise and the ingest drop are tracked for
the next release in #3258.
