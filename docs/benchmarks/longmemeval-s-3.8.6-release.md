# LongMemEval-S — 3.8.6 release

3.8.6 is a fix release. Since 3.8.5 these changes reach code the benchmark
exercises:

- FTS query building: NEAR operands with punctuation stay quoted (#3303),
  tokens made only of parentheses act as delimiters (#3477), `AND`/`OR`/`NOT`
  next to a quote are spaced out (#3479), and configured stopwords apply
  before the CJK and Arabic expansion (#3447).
- Ranking cost: queries of 128 or more terms sort by rank then rowid (#3381),
  and the raw observation fallback is limited to the project's rowid range
  (#3472). Small sessions read their observations through the session index
  (#3465).
- The link scanner moves to version 6 (HTML literals and autolink labels), so
  existing pages are re-indexed once.

Embeddings and the ranking formula did not change. The run covers all 470
answerable LongMemEval-S questions in the default zero-LLM FTS mode and with the
in-process local embedder, both with the observation stream on and the reranker
off, which are the shipped defaults.

- commit: `5eb3b7e4ea3666d2f1dfa66f6c087354bbefb2c3`, the 3.8.6 release commit
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`), the same as 3.8.5
- hardware: AMD Ryzen 9 7950X3D 16-Core Processor (32 threads), with no other
  local builds running. The full CI matrix ran on GitHub's runners.
- commands: the same as 3.8.4, after building `ai-memory` and `ai-memory-eval`
  in release mode.
- run dirs: `evals/runs/2027-01-01T09-31-15-72278902Z-retrieval` (FTS) and
  `evals/runs/2027-01-01T09-48-54-796941411Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 20 ms | 170 ms | 528.0 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 26 ms | 120 ms | 522.9 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 14 ms | 33 ms | 509.9 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 141 ms | 215 ms | 619.2 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 38 ms | 72 ms | 593.6 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 13 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 22 ms | 112 ms | 524.6 |

Ingest: 278,787 items in 1,403 requests, 44 items/s per question stream; per
question p50/p95 13,377/15,060 ms; run wall clock 1,057.7 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.760 | 0.902 | 0.943 | 0.977 | 0.874 | 0.943 | 89 ms | 305 ms | 529.3 |
| knowledge-update | 72 | 0.806 | 0.986 | 0.986 | 1.000 | 0.938 | 0.986 | 99 ms | 248 ms | 519.2 |
| multi-session | 121 | 0.810 | 0.950 | 0.975 | 0.983 | 0.837 | 0.916 | 79 ms | 110 ms | 508.6 |
| single-session-assistant | 56 | 0.839 | 0.857 | 0.893 | 0.946 | 0.893 | 0.946 | 272 ms | 377 ms | 618.0 |
| single-session-preference | 30 | 0.400 | 0.833 | 0.900 | 0.967 | 0.900 | 0.967 | 122 ms | 165 ms | 596.3 |
| single-session-user | 64 | 0.766 | 0.906 | 0.969 | 0.984 | 0.969 | 0.984 | 65 ms | 77 ms | 484.0 |
| temporal-reasoning | 127 | 0.732 | 0.843 | 0.906 | 0.969 | 0.811 | 0.915 | 95 ms | 231 ms | 522.8 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,403 requests, 32 items/s per question stream; per question
p50/p95 18,715/20,762 ms; run wall clock 1,483.2 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.8.5

FTS accuracy is identical to 3.8.5 in every slice and at every cutoff, so the
query-building fixes leave the benchmark's English questions unchanged. Mean
context is 528.0 tokens, as before. Query latency is 20 ms at p50 and 170 ms at
p95, the same as 3.8.5; ingest went from 45 to 44 items/s.

Local embeddings, change from 3.8.5:

| slice | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 |
|---|---|---|---|---|---|---|
| overall | +0.003 | −0.002 | +0.007 | −0.004 | +0.004 | −0.002 |
| knowledge-update | −0.013 | 0 | 0 | 0 | −0.013 | +0.007 |
| multi-session | −0.008 | −0.009 | 0 | −0.009 | −0.001 | −0.002 |
| single-session-assistant | 0 | 0 | 0 | 0 | 0 | 0 |
| single-session-preference | 0 | +0.033 | +0.033 | −0.033 | +0.033 | −0.033 |
| single-session-user | 0 | 0 | 0 | 0 | 0 | 0 |
| temporal-reasoning | +0.023 | −0.007 | +0.016 | 0 | +0.014 | −0.001 |

Overall hit@5 is back to 0.943 (3.8.4: 0.945, 3.8.5: 0.936), and the other
overall moves sit inside the usual ±0.005 run-to-run band. The slice moves are
one or two questions each and point both ways; single-session-preference again
reverses the ±0.033 it recorded against 3.8.4. With FTS identical and the
embedding code unchanged, this looks like the cold-run variance #3361 tracks
rather than an effect of this release. Query latency went from 90 to 89 ms at
p50 and from 299 to 305 ms at p95; local ingest from 31 to 32 items/s.
