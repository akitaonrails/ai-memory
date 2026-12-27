# Releasing and maintaining ai-memory

Maintainer rules behind [`AGENTS.md`](../AGENTS.md): branches, release gates,
post-release steps, pull request evaluation and competitor research. Read this
before you cut a release, retarget or forward-merge a branch, evaluate a pull
request, or edit a competitor claim.

Version bumps and release tags always need explicit user approval.

## Versioning and branches

- **Semantic versioning:** patch = fixes; minor = additive (new CLI
  subcommands, MCP tools, config keys, a new agent harness or LLM
  provider); major = breaking (on-disk format without migration, removed
  subcommands, breaking MCP schema changes, big rewrites).
- **Release cadence and ordering.** Batch tickets by semver impact and
  ship fixes as a patch release promptly — never let a bug fix wait on
  unreleased feature work. The `[Unreleased]` section signals the bump:
  only `### Fixed` → patch; any `### Added` → minor; anything breaking →
  major. Bucket incoming work at triage with the `breaking-change` label
  and version milestones.
- **Branch model.** `main` is the patch line: it takes fixes and docs only
  (`[Unreleased]` holds only `### Fixed`), and patch tags are cut from it.
  Additive work targets the standing `release/X.Y` branch for the next
  minor or major (currently `release/3.9`). Keep `main` an
  ancestor of it by forward-merging
  `main` into it after every fix lands, never the reverse; when a patch
  release ships, rebuild the branch's `[Unreleased]` as only its own entries
  so released sections stay identical to `main`'s. A fix lands on `main`
  first. To ship the minor, merge `release/X.Y` into `main`, run the release
  gates on that SHA and tag from `main`; the old `release/X.Y` then goes
  dormant. Fixes to code that exists only on `release/X.Y` target that branch.

- **CHANGELOG rotation.** `CHANGELOG.md` holds the current major line; when a
  new major ships, `bin/release` moves the previous major's sections and
  compare links to `docs/changelog/<major>.x.md`
  (`scripts/changelog_sections.py archive`). Archived sections stay frozen, and
  the frozen check reads both places.

## Before a release

- **CI pacing: fast per merge, full matrix before release.** Every
  implementation merge gates on the fast Linux jobs (plus the Windows jobs
  that its path filter triggers; see [CI workflows](development.md#shell-checks-and-ci-workflows)). The full macOS/Windows
  legs run on a `full-ci` PR label, nightly (windows), or manual dispatch.
  `ci.yml` does not run on pushes to `release/*`: after pushing there
  directly, dispatch `ci` (and `windows` if platform paths changed) on that
  SHA. Running the full matrix is **mandatory right before a release**: dispatch `ci` (macOS legs) and `windows` on the exact
  release-candidate SHA and wait for green before tagging. Nix follows the
  same rule: Darwin nix build and the privileged NixOS container smoke need
  `nix` / `full-ci`, schedule, or dispatch (not every `Cargo.lock` bump).
  Never tag a release whose SHA lacks a green full matrix.
- **Check the latest ai-jail release before every release.** `ai-memory run`
  re-execs harnesses under ai-jail and passes its flags, so a new ai-jail can
  add, rename or change what a flag does. Before tagging, compare the newest
  release (`gh release list -R akitaonrails/ai-jail`, and `ai-jail --help` from
  it) with what ai-memory models: `JAIL_TOGGLES`, `RESERVED_JAIL_FLAGS` and
  `build_ai_jail_invocation` in `crates/ai-memory-workstream/src/jail.rs`, the
  wrapper contract in `jail_contract.rs` (`ai-jail capabilities --json`, the
  `--harness` names, which provider keys ai-jail forwards per harness, and the
  `status --json` blocker codes; the real-binary tests in
  `tests/suite/yolo_ai_jail.rs` run against the installed one), the checklist notes, and `docs/design-yolo-safety-ai-jail.md`. Look for new flags
  worth offering, changed defaults or semantics (2.15's `--github` also shares
  the keyring token), and flags ai-memory passes that changed or were removed.
  Adjust the integration in the same release, or say in the release notes which
  ai-jail version was checked and that nothing needed changing.
- **A release that touches retrieval re-runs the retrieval benchmark once,
  on the final release candidate, and compares it with the previous
  release.** A full run takes about half an hour on an idle host (FTS about
  a minute, local embeddings 22-30 minutes, nearly all of it CPU-bound
  embedding ingest) and hours when it shares the CPU with builds, so it runs
  alone and is never run speculatively:
  - *Only when needed.* First diff the range against the last tag for
    retrieval code (store reader and ranking, the hook capture to
    observation path, consolidation output that pages are built from,
    embeddings, the `evals/` harness). When nothing there changed, carry the
    previous published numbers forward and say so in the release notes,
    with that diff as the evidence.
  - *Once, after code freeze.* Run it a single time on the final
    release-candidate tree, after the last code change including audit
    fixes; later docs-only or version-only commits do not invalidate it.
    Never run it on intermediate branches or pull request heads.
  - *What to run and compare.* The LongMemEval-S harness (`evals/`, see
    `docs/benchmarks/README.md`) on the full 470-question set for zero-LLM
    FTS and for the default local embeddings, with the same flags as the last
    published run. Diff every slice, not only the overall number, against the
    previous release's published report for accuracy (`hit@k`, `recall@k`),
    latency (query p50/p95), context tokens (raw and top-five) and ingest
    throughput, and say for each material change whether it is a deliberate
    trade the CHANGELOG states or a possible regression. Run-to-run noise is
    about ±0.005 overall and ±0.02–0.03 on small slices.
  - *Published local numbers come from a cold run.* Run the release
    candidate's local leg with `--no-embedding-cache`. A cached run reuses
    one earlier cold run's document vectors, its ingest throughput and query
    latency measure the cache, and its key names the model, not the
    embedding code. Cached
    runs are for iteration: re-running the questions that moved, or comparing
    two builds without the cold-run variance (`docs/benchmarks/README.md`).
  - *A drop does not block the release.* Publish the honest numbers in
    `docs/benchmarks/`, keep `docs/comparison.md` and
    `docs/competitive-parity.md` in step, and open an issue for the next
    release with the slice deltas, run dirs and suspected commits, to decide
    there whether it is a regression, noise or a warranted trade. A release
    that touches retrieval should still aim to improve these numbers.

## After a release

- **Every release updates the Homebrew tap — do not forget it.** After
  `release.yml` publishes the GitHub release and its per-target tarballs,
  update `~/Projects/homebrew-tap/Formula/ai-memory.rb`: bump `version` and
  set each platform `sha256` to the value from the release's published
  `ai-memory-<target>.tar.gz.sha256` assets (`macos-aarch64`, `macos-x86_64`,
  `linux-aarch64`, `linux-x86_64`), then commit (`ai-memory X.Y.Z`) and push
  the tap. Verify each `sha256` matches the published asset before pushing — a
  wrong hash makes `brew install` fail for everyone. This is a mandatory,
  recurring post-release step (it has been forgotten repeatedly); do not rely
  on a contributor PR to the tap to remember it.
- **Check the Scoop bucket after every release.** `release.yml`'s `scoop`
  job pushes `bucket/ai-memory.json` to `akitaonrails/scoop-bucket`, but it
  only warns and skips when `SCOOP_BUCKET_TOKEN` is missing or cannot push.
  After the release, confirm the job ran green and that the bucket's manifest
  names the new version and the hashes from
  `ai-memory-windows-x86_64.zip.sha256` (`64bit`) and
  `ai-memory-windows-aarch64.zip.sha256` (`arm64`).
- **Reclaim build storage after every release — run `cargo clean`.** The
  multi-worktree, multi-target-dir release flow (integration worktrees, per-agent
  worktrees, separate `CARGO_TARGET_DIR`s) leaves many stale 100–180 MB test
  binaries behind and has exhausted disk (see the `target/` bloat note under
  [Platform notes](development.md#platform-notes)). Once a release is tagged and its artifacts are published, run
  `cargo clean` (and `cargo clean` in each release worktree / extra target dir
  you created, then remove finished `git worktree`s). This is a mandatory
  post-release cleanup step, not optional housekeeping — treat it like the tap
  bump above. During normal development, the weekly `cargo clean` and
  `cargo clean-all --keep-days 7` described under [Platform notes](development.md#platform-notes) are the
  lighter-touch equivalent.

## Pull request evaluation

- **PR evaluation:** audit each PR (pros, cons, recommended fix) and carry
  approved tickets through yourself: resolve soft blockers (rebase or base
  retarget, missing tests/docs/CHANGELOG, small fixes and easy decisions) as
  maintainer commits; ask the author only about a hard blocker you cannot
  resolve. Once the maintainer approves a batch, push each green task to its
  branch as it finishes. Version bumps and tags always need explicit
  approval.

## Competitor research

- **Competitor research keeps the comparison docs in sync — never let them
  go stale.** Any new competitor research pass, or a correction to an existing
  one, must land its findings in the comparison docs in the *same* change, not
  just in a research note: update `docs/comparison.md` (the public camp table +
  positioning + "coming from …" migration notes), `docs/research-2026-landscape.md`
  (the §3 camp entry + §6 sources, appending per the no-standalone-doc
  convention), and `docs/competitive-parity.md` (the migration verdict + the
  "did we copy without improving?" audit) wherever the finding applies. When a
  competitor is reclassified or a claim is corrected, fix the camp table *and*
  every per-tool claim that repeats it — a benchmark number, a "not file-first",
  a camp label. This is a recurring failure: the Sept-2026 parity audit found
  Supermemory mislabeled as a fact extractor, agentmemory's `0.967` attributed
  to the wrong benchmark, and basic-memory's shipped reranking/Teams unrecorded.
  Treat a stale claim in `comparison.md` (the doc that promises to be *fair*) as
  a defect, not a nicety.
