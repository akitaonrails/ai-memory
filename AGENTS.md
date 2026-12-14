# AGENTS.md — ai-memory contributor guide

This file provides high-signal, repo-specific guidance for AI agents working in this repository. Every line answers "Would an agent likely miss this without help?" If not, leave it out.

## Project Overview

- ai-memory is a self-contained Rust binary providing cross-session memory; quit Claude Code, open Codex, continue.

## Repository Layout

- **Key crates/directories**:
  - `ai-memory-core`: domain types, errors, IDs (no IO).
  - `ai-memory-store`: SQLite + writer actor + reader pool + decay math.
  - `ai-memory-wiki`: atomic markdown writes, file watcher, git.
  - `ai-memory-mcp`: rmcp transport + tool router + admin routes.
  - `ai-memory-hooks`: payload schemas, sanitizer, `/hook` ingress.
  - `ai-memory-llm`: provider auth boundary + `LlmProvider` / `Embedder` traits.
  - `ai-memory-consolidate`: Karpathy ingest / lint / sweep / auto-improve pipeline.
  - `ai-memory-web`: read-only `/web` UI and `/api/v1` JSON routes.
  - `ai-memory-workstream`: read-only native transcript + launch adapters (`ai-memory run`).
  - `evals`: live A/B harness; workspace member, not shipped.
  - `companions/`: optional companion crates (importer, client, relay, wikisync, macos, ts, desktop) — own workspace, not root.
  - `hooks/`: per-agent lifecycle hook bundles (shell/native).
  - `plugins/`: generated marketplace plugins; edit templates in `crates/ai-memory-cli/templates/plugin/`.
  - `bin/`: host wrapper scripts (`ai-memory`, `deploy`, `release`).
  - `install.sh`: two-command native install (step one: release asset).
  - `INSTALL_FOR_AGENTS.md`: how an AI agent installs ai-memory for its user.
  - `docker/`: Dockerfile, compose files, TLS proxy templates.
  - `packaging/`: AUR/RPM/Scoop/systemd/launchd/sysusers/tmpfiles/env native packaging assets.
  - `nix/`, `flake.nix`: Nix package + NixOS module.
  - `scripts/`: packaging checks, hook installer, acceptance scripts.
  - `tests/`: e2e smoke (`e2e/handoff_smoke.sh`), hook shell tests, fixtures.
  - `docs/`: architecture, design decisions, install/deploy/usage guides.

## Essential Commands

- `cargo t` – run everyday tier tests (fast, all shipped crates).
- `cargo tf` – run full gate (slow tier, pre-push hook, CI).
- `cargo fmt --all -- --check` – format and check.
- `cargo clippy --workspace --all-targets -- -D warnings` – lint.
- `cargo deny check` – dependency policy.
- `cargo nextest run --workspace --all-targets --profile ci` – full CI test run.
- `cargo clean` – remove stale build artifacts.
- `cargo clean-all --keep-days 7 <dir>` – delete target dirs not built in last week.
- `cargo install cargo-clean-all --locked` – install helper for cleaning.

## Build and Test Loops

- **Everyday tier**: `cargo t` (fast, default profile).
- **Full gate**: `cargo tf` (includes slow tier, pre-push hook, CI).
- **Slow tier**: tests in `slow` or `stress` modules run only under `cargo tf` or CI.
- **Integration tests**: add to `tests/suite/` and declare with `mod name;` in entry file.
- **Shared test helpers**: `crates/ai-memory-test-support` (dev-dependency only).
- **Pre-push hook**: `scripts/install-git-hooks.sh` runs full tier; bypass with `git push --no-verify`.
- **Regenerating web stylesheet**: `TAILWIND_BUILD=1 cargo build -p ai-memory-web`; commit result.

## Platform Notes

- **macOS**: set `SSL_CERT_FILE=/etc/ssl/cert.pem` for reqwest; `touch target/.metadata_never_index` after `cargo clean`.
- **Windows (GNU toolchain)**: configure `rustflags` in `~/.cargo/config.toml` for lld linking; add Defender exclusions via PowerShell.
- **CI**: Linux/macOS run `cargo nextest run --workspace --all-targets --profile ci`; Windows runs `cargo test --workspace --all-targets`; add `windows` label for PRs touching platform-sensitive paths.
- **Nix**: path-filtered PRs run `x86_64-linux`; `aarch64-darwin` and NixOS container smoke on schedule or `workflow_dispatch`.

## Key Invariants (do not violate)

- One config-read path: `Config::load()` at startup; never re-read env.
- Single-writer SQLite actor: all writes through one `mpsc` channel to dedicated thread.
- Indexes commit in same transaction as data; no background index-after-return tasks.
- Typed 3-tuple identity `(workspace_id, project_id, path)` on every domain row.
- Hooks fire-and-forget and bounded (≤200 ms); Windows PS bundle exception (3 s capture, 2 s briefing/handoff).
- Privacy strip is typed boundary: `Sanitized<NewObservation>` constructor only via `sanitize()`.
- JSON-schema structured outputs only for LLM calls; no XML/wrapper libraries.
- Provider auth resolves before provider construction; never read env vars directly.
- Tracing subscribers filter own module; no feedback loops.
- Multi-session/multi-user access: pages shared, batons owned; divergent concurrent writes supersede, never destroy; handoff claimed exactly once; active-project pointer keyed by caller's coordinate.

## Security Considerations

- Default bind: `127.0.0.1:49374`; non-loopback requires `AI_MEMORY_AUTH_TOKEN` and `AI_MEMORY_ALLOWED_HOSTS`.
- Never commit secrets; gitleaks runs in CI; keep tokens out of docs, fixtures, tests.
- Sanitization is trust boundary; do not create paths that bypass it or hook backpressure.
- Capture exclusions (`[capture] ignore_paths`) drop file-tool events before spool/transport/logs/storage.
- Auth ladder (`docs/users.md`): anonymous → static root bearer → proxy-asserted user → DB-user tokens → 401 unknown; `/admin/*` root-only after first DB user.
- Dependency policy: `cargo deny --all-features check` and `cargo audit` in CI; match existing versions/idioms.
- Destructive ops (`purge-project`, `reset`, `restore`) require confirmation flags and live-process checks.

## Testing

- Add focused regression tests for every bug fix; parsers, ID derivation, retention/decay math.
- Filesystem tests use temp dirs or injected roots; never depend on real user home.
- Security-boundary tests are adversarial and mandatory; each invariant has a test that fails if guard removed.
- New disk+SQL mutations need recovery/rollback tests.
- Upgrade path: answer three questions (existing data look, first-time encounter, half-migrated detection) and offer lossless fix; non-interactive paths print exact command.

## Maintenance

- CHANGELOG is merge gate: any user-visible change must add entry under `## [Unreleased]` with Keep-a-Changelog heading and update README/docs references; CI rejects duplicates or edits to released sections.
- Run humanizer on new or heavily edited prose; strips AI patterns while preserving facts; code blocks, commands, paths, anchors unchanged.
- Competitor research must sync comparison docs (`docs/comparison.md`, `docs/research-2026-landscape.md`, `docs/competitive-parity.md`) in same change; stale claims are defects.
- CI pacing: fast per merge, full matrix before release; `ci.yml` gates fast Linux jobs; `full-ci` label runs macOS/Windows legs; never tag release without green full matrix.
- Release cadence: batch tickets by semver impact; patch releases promptly; minor for additive work; major for breaking changes.
- Branch model: `main` is patch line (fixes/docs only); `release/X.Y` for additive work; merge `release/X.Y` into `main` before tagging; old `release/X.Y` dormant after tag.
- Every release updates Homebrew tap (`ai-memory X.Y.Z` commit) and verifies `sha256` hashes; do not forget.
- Check Scoop bucket after each release; ensure `bucket/ai-memory.json` manifest names new version and hash.
- Check latest ai-jail release before tagging; compare `JAIL_TOGGLES`, `RESERVED_JAIL_FLAGS`, harness capabilities, and integration tests; adjust integration if needed.
- Release touching retrieval re-runs retrieval benchmark once on final candidate; compare with previous release; publish honest numbers; treat drop as regression unless justified.
- Reclaim build storage after each release: run `cargo clean` (and `cargo clean` in each release worktree/extra target dir); remove finished `git worktree`s.