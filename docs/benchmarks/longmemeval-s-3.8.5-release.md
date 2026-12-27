# LongMemEval-S — 3.8.5 release

3.8.5 is a fix release. Since 3.8.4 these changes reach code the benchmark
exercises:

- #3343: reference links and Markdown links that wrap onto another line are
  indexed, which feeds the link-neighbor stream; the link scanner moves to
  version 5, so existing pages are re-indexed once.
- Sanitizer changes on the capture path: a linear boundary pass for operator
  patterns (#3320), credentials glued after a terminal escape sequence
  (#3346), and the page-path case-folded key check (#3344).

Embeddings and the ranking formula did not change. The run covers all 470
answerable LongMemEval-S questions in the default zero-LLM FTS mode and with the
in-process local embedder, both with the observation stream on and the reranker
off, which are the shipped defaults.

- commit: `233cb2688095792664708bf2828a4a21c0452c72`, the 3.8.5 release commit
- dataset: `longmemeval_s` (sha256 `08d8dad4be43ee20…`), the same as 3.8.4
- hardware: AMD Ryzen 9 7950X3D 16-Core Processor (32 threads), with no other
  local builds running. The full CI matrix ran on GitHub's runners.
- commands: the same as 3.8.4, after building `ai-memory` and `ai-memory-eval`
  in release mode.
- run dirs: `evals/runs/2026-12-27T21-28-26-477090508Z-retrieval` (FTS) and
  `evals/runs/2026-12-27T21-45-50-267974421Z-retrieval` (local, cold).

## Zero-LLM FTS + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.851 | 0.921 | 0.953 | 0.970 | 0.894 | 0.934 | 20 ms | 170 ms | 528.0 |
| knowledge-update | 72 | 0.972 | 0.986 | 1.000 | 1.000 | 0.986 | 0.993 | 27 ms | 125 ms | 522.9 |
| multi-session | 121 | 0.793 | 0.917 | 0.967 | 0.983 | 0.820 | 0.893 | 14 ms | 34 ms | 509.9 |
| single-session-assistant | 56 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 146 ms | 216 ms | 619.2 |
| single-session-preference | 30 | 0.367 | 0.567 | 0.733 | 0.867 | 0.733 | 0.867 | 40 ms | 70 ms | 593.6 |
| single-session-user | 64 | 0.922 | 1.000 | 1.000 | 1.000 | 1.000 | 1.000 | 6 ms | 13 ms | 463.9 |
| temporal-reasoning | 127 | 0.850 | 0.898 | 0.921 | 0.937 | 0.849 | 0.894 | 24 ms | 118 ms | 524.6 |

Ingest: 278,787 items in 1,403 requests, 45 items/s per question stream; per
question p50/p95 13,193/14,771 ms; run wall clock 1,042.5 s; 0 documents over
16 KiB; 0/470 answered from the raw-observation fallback.

## Local embeddings (cold) + observation stream

| slice | n | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 | p50 | p95 | ctx tok mean |
|---|---|---|---|---|---|---|---|---|---|---|
| overall | 470 | 0.757 | 0.904 | 0.936 | 0.981 | 0.870 | 0.945 | 90 ms | 299 ms | 529.8 |
| knowledge-update | 72 | 0.819 | 0.986 | 0.986 | 1.000 | 0.951 | 0.979 | 103 ms | 250 ms | 518.7 |
| multi-session | 121 | 0.818 | 0.959 | 0.975 | 0.992 | 0.838 | 0.918 | 80 ms | 115 ms | 508.5 |
| single-session-assistant | 56 | 0.839 | 0.857 | 0.893 | 0.946 | 0.893 | 0.946 | 275 ms | 358 ms | 619.2 |
| single-session-preference | 30 | 0.400 | 0.800 | 0.867 | 1.000 | 0.867 | 1.000 | 117 ms | 176 ms | 597.7 |
| single-session-user | 64 | 0.766 | 0.906 | 0.969 | 0.984 | 0.969 | 0.984 | 63 ms | 82 ms | 485.0 |
| temporal-reasoning | 127 | 0.709 | 0.850 | 0.890 | 0.969 | 0.797 | 0.916 | 99 ms | 231 ms | 523.4 |

Model `all-MiniLM-L6-v2`, embedded cold (`--no-embedding-cache`). Ingest:
278,787 items in 1,403 requests, 31 items/s per question stream; per question
p50/p95 19,108/21,355 ms; run wall clock 1,515.2 s; 0 documents over 16 KiB;
0/470 answered from the raw-observation fallback.

## Comparison with 3.8.4

FTS accuracy is identical to 3.8.4 in every slice and at every cutoff. Mean
context is 528.0 tokens (3.8.4: 527.9). Query latency went from 22 to 20 ms at
p50 and from 185 to 170 ms at p95, and ingest from 44 to 45 items/s.

Local embeddings, change from 3.8.4:

| slice | hit@1 | hit@3 | hit@5 | hit@10 | recall@5 | recall@10 |
|---|---|---|---|---|---|---|
| overall | −0.003 | +0.004 | −0.009 | +0.007 | −0.011 | +0.007 |
| knowledge-update | +0.013 | 0 | −0.014 | 0 | 0 | 0 |
| multi-session | −0.017 | +0.009 | 0 | +0.009 | 0 | +0.002 |
| single-session-assistant | 0 | −0.018 | 0 | +0.017 | 0 | +0.017 |
| single-session-preference | 0 | 0 | −0.033 | +0.033 | −0.033 | +0.033 |
| single-session-user | +0.016 | +0.015 | 0 | 0 | 0 | 0 |
| temporal-reasoning | −0.008 | +0.007 | −0.016 | 0 | −0.032 | +0.005 |

Overall hit@5 (−0.009) and recall@5 (−0.011) are just past the usual ±0.005
run-to-run band, while hit@10 and recall@10 rose by about as much. Most slice
moves are one or two questions and point both ways; several reverse the moves
the 3.8.4 run recorded against 3.8.2 (single-session-preference ∓0.033). The
largest is temporal-reasoning recall@5 (−0.032). With FTS unchanged, nothing in
this release is known to explain a real change in the embedding stream, so it
is tracked in #3361 for the next release rather than treated as a regression
here. Query latency went from 103 to 90 ms at p50 and from 340 to 299 ms at p95;
local ingest from 28 to 31 items/s.
