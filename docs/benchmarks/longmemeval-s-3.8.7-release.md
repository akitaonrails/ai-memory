# LongMemEval-S — 3.8.7 release

3.8.7 is a fix release. Since 3.8.6 these changes reach code the benchmark
exercises:

- FTS query building: `title:` and `body:` column filters are recognized in any
  ASCII case, so `Title: foo` now searches the title column instead of the
  words "Title" and "foo" across all columns (#3540).
- Ranking cost: the raw observation fallback for long prompts filters other
  projects' interleaved rows before ranking, using the same 128-term rank then
  rowid order pages use since #3381 (#3545). A test checks the results match a
  plain rank-ordered query.

Embeddings and the ranking formula did not change. The run covers all 470
answerable LongMemEval-S questions in the default zero-LLM FTS mode and with the
in-process local embedder, both with the observation stream on and the reranker
off, which are the shipped defaults.

- commit: `e75bbe61f8313d036741d7cfe7e68b5e6f8baebe`, the last code change
  before the 3.8.7 version bump
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`), the same as 3.8.6
- hardware: AMD Ryzen 9 7950X3D 16-Core Processor (32 threads), with no other
  local builds running
- commands: the same as 3.8.4, after building `ai-memory` and `ai-memory-eval`
  in release mode
- run dirs: `evals/runs/2027-01-02T13-21-32-045965166Z-retrieval` (FTS) and
  `evals/runs/2027-01-02T13-39-04-233820773Z-retrieval` (local, cold)

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 19 ms | 170 ms | 528.0 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 25 ms | 116 ms | 522.9 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 13 ms | 33 ms | 509.9 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 141 ms | 209 ms | 619.2 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 39 ms | 69 ms | 593.6 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 13 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 22 ms | 112 ms | 524.6 |

Ingest: 278,787 items in 1,403 requests, 44 items/s per question stream; per
question p50/p95 13,270/14,744 ms; run wall clock 1,050.9 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.760 | 0.909 | 0.940 | 0.970 | 0.870 | 0.936 | 89 ms | 295 ms | 530.0 |
| knowledge-update | 72 | 0.819 | 0.986 | 0.986 | 1.000 | 0.931 | 0.986 | 98 ms | 246 ms | 519.0 |
| multi-session | 121 | 0.818 | 0.959 | 0.975 | 0.983 | 0.831 | 0.914 | 78 ms | 109 ms | 509.0 |
| single-session-assistant | 56 | 0.839 | 0.857 | 0.893 | 0.893 | 0.893 | 0.893 | 273 ms | 383 ms | 618.5 |
| single-session-preference | 30 | 0.400 | 0.767 | 0.867 | 0.967 | 0.867 | 0.967 | 119 ms | 182 ms | 598.9 |
| single-session-user | 64 | 0.766 | 0.906 | 0.969 | 0.984 | 0.969 | 0.984 | 66 ms | 81 ms | 485.5 |
| temporal-reasoning | 127 | 0.717 | 0.874 | 0.906 | 0.969 | 0.814 | 0.916 | 98 ms | 227 ms | 523.5 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,403 requests, 32 items/s per question stream; per question
p50/p95 18,638/20,749 ms; run wall clock 1,480.2 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.8.6

FTS accuracy is identical to 3.8.6 in every slice and at every cutoff: the
benchmark's questions contain no capitalized `Title:` or `Body:` prefixes, and
the long-prompt change keeps the same results. Mean context is 528.0 tokens, as
before. Query latency is 19 ms at p50 (was 20) and 170 ms at p95; ingest stays
at 44 items/s.

Local embeddings, change from 3.8.6:

| slice | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 |
|---|---|---|---|---|---|---|
| overall | 0 | +0.007 | −0.003 | −0.007 | −0.004 | −0.007 |
| knowledge-update | +0.013 | 0 | 0 | 0 | −0.007 | 0 |
| multi-session | +0.008 | +0.009 | 0 | 0 | −0.006 | −0.002 |
| single-session-assistant | 0 | 0 | 0 | −0.053 | 0 | −0.053 |
| single-session-preference | 0 | −0.066 | −0.033 | 0 | −0.033 | 0 |
| single-session-user | 0 | 0 | 0 | 0 | 0 | 0 |
| temporal-reasoning | −0.015 | +0.031 | 0 | 0 | +0.003 | +0.001 |

Overall hit@5 is 0.940 (3.8.6: 0.943), inside the usual ±0.005 run-to-run band,
and hit@3 rose by 0.007. Overall hit@10 and recall@10 fell by 0.007. Most of
that is three single-session-assistant questions (−0.053 at hit@10 on a
56-question slice), which is more than that slice usually moves.
Single-session-preference again swings by one or two questions. With FTS
identical and no change to the embedding code, this looks like the cold-run
variance #3361 tracks rather than an effect of this release, and the slice
deltas are recorded there. Query latency is 89 ms at p50 (unchanged) and 295 ms
at p95 (was 305); local ingest stays at 32 items/s.
