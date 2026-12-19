# Paired stock lexical starter

This runs the same raw-query lexical fixture, seeder, search adapter and scoring
rules against two native CLI builds. Each seed shuffles case order once for both
arms. Starting arm is seeded and alternates thereafter; no simultaneous
servers. Every arm/seed gets a disposable profile and database, synthetic data,
an ephemeral local token, embedding provider disabled, and loopback HTTP.
No work on live systems. Run only trusted native builds; the temporary profile
is not an operating-system security sandbox.

From each separate **clean source checkout**, build with the same pinned
toolchain and flags, for example:

```sh
cargo +1.95.0 build --locked -p ai-memory-cli --bin ai-memory
```

Immediately create a JSON manifest outside the checkout for each build:

- `commit`: `git rev-parse HEAD` (full SHA); `tree`: `git rev-parse HEAD^{tree}`.
- `cargo_lock_sha256`, `binary_sha256`: SHA-256 of Cargo.lock and the executable.
- `version`: stdout from the executable with `--version`.
- `rustc_verbose`: stdout from `rustc +1.95.0 -vV`; `target`, `profile`,
  `features` and `build_command`: effective target triple, Cargo profile,
  feature selection (e.g. `default`), exact command used.

The runner checks the manifest against the clean worktree, artifacts, version,
and local ancestry, and rejects differing declared build settings. The
manifest attests build provenance; checksums do not prove a binary originated
from those sources. Build and hash in a trusted environment; record nondefault
compiler flags/toolchain overrides separately and do not compare unlike builds.
For a control, use one verified build for both arms and pass
`--same-binary-control`; a stock comparison rejects identical executable bytes.

```sh
python3 -B evals/paired_bench/run.py \
  --old-repo /path/old --old-binary /path/old/target/debug/ai-memory --old-manifest /path/old.json \
  --new-repo /path/new --new-binary /path/new/target/debug/ai-memory --new-manifest /path/new.json \
  --seeds 1729 8675309 20261218 --repeats 5 > /path/outside/repo/paired.json
python3 -B -m unittest discover -s evals/paired_bench -v
```

JSON contains fixture and driver hashes, host facts, run order, per-arm summaries,
first-request per-case quality, and individual request timings. More repeats or
seeds do not add independently labeled cases. Initial and repeated request
timings exclude startup and seeding and neither imply OS cache state. Transport
errors and out-of-scope responses abort rather than silently dropping data.
If an older build lacks the common search/seed contract, report it as
incomparable; don't replace missing quality results with zero. This is a small
synthetic smoke for the benchmark method, not held-out evidence, target-host
capacity, compatibility certification, or release acceptance.
