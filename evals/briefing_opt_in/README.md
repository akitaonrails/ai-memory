# Optional settled briefing: contract and cost

Run against a pinned native binary from the repository root:

```sh
python3 -B -m unittest discover -s evals/briefing_opt_in -q
python3 -B evals/briefing_opt_in/compare.py --binary target/debug/ai-memory --rounds 40
```

Each run starts a fresh disposable loopback server, with embeddings disabled. It
alternates the order of omitted, explicit false, and true in shuffled three-arm
blocks. One warm-up block is excluded from the p50/p95 and byte counts. The
positive fixture checks a current decision, a standing rule, unchanged ordinary
briefing sections, and exclusion of a sibling project's decision. The negative
fixture has no settled entries, so even the opt-in omits the field. Both fixtures
require private no-store response headers. Run several independent repetitions
and report their range; record the binary commit, environment, and rounds.

Byte count is the complete response payload; parsed equality of ordinary
sections is not byte-for-byte wire equality. This is a small contract and cost
probe, not a retrieval quality benchmark or proof of tenant isolation. It uses
one synthetic operator, does not assess ranking or label real long-task
outcomes, and cannot justify enabling the option by default. The upstream
binary before the opt-in implementation is expected to fail the positive
contract because it does not return the extra field.

## First native run

Five fresh Linux loopback runs, 40 timed requests per arm and fixture per run,
with a locked Rust 1.95.0 debug build of the fork. The runtime source matches
`b58f920` (the follow-up changes only tests and documentation).

- Positive fixture: omitted and false were both 642 bytes. True was 835 bytes:
  +193 bytes for two references, with all ordinary fields unchanged.
- Empty fixture: all three arms were 533 bytes.
- Positive per-run p95 ranges: omitted 3.85–10.43 ms, false 3.84–8.38 ms,
  true 3.86–8.91 ms. The overlapping ranges are not evidence of a speedup.
