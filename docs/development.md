# Developing ai-memory

Reference detail behind [`AGENTS.md`](../AGENTS.md): the technology stack,
companion builds, platform setup, CI workflows and the documentation map.
`AGENTS.md` keeps the rules that apply to every change and says when to read
each section here.

## Project overview

ai-memory is a self-contained Rust binary that gives AI coding agents
long-term, cross-session memory over MCP and lifecycle hooks. Quit Claude
Code mid-task, open Codex in the same directory, and continue without
re-explaining context.

Core design:

- **Markdown-in-git is the source of truth.** The wiki lives at
  `<data_dir>/wiki/`, is editable by hand, and every consolidation pass
  produces a git commit (via `git2`).
- **SQLite is the derived index** (`<data_dir>/db/memory.sqlite`, WAL
  mode): FTS5 search, sessions, observations, handoffs, users, audit log,
  entity/page links, embeddings, and the optional managed-workstream ledger.
  One writer actor owns the writer connection; reads go through a read-only
  pool.
- **Capture is automatic** through agent lifecycle hooks that POST
  sanitized, bounded observations to the server (`/hook`). The server
  compiles session observations into durable wiki pages (Karpathy-style
  "compile, not retrieve").
- **Retrieval** is FTS5 + lexical entity-match + link-neighbor RRF, with
  optional vector RRF when an embedding provider is configured, an
  observation-evidence stream over `observations_fts` that votes for session
  pages (on by default, `[retrieval] observation_stream`), default
  `[retrieval] tool_result_weight = 0.85` provenance demotion, optional
  post-fusion `reranker` (`local` `hs-rerank-1`, `llm`, or `decisions-choice`),
  plus bounded raw-observation fallback.
- **LLM is opt-in.** Zero-LLM mode still captures, searches (FTS5), and
  writes rule-based summaries. Providers (Anthropic, Anthropic OAuth,
  OpenAI, OpenAI/Codex OAuth, GitHub Copilot, Gemini, Vertex AI, Amazon
  Bedrock, OpenCode, OpenAI-compatible endpoints, Cursor Agent CLI) enable
  consolidation, lint, and the auto-improvement loop.
- **Per-project isolation by construction**: every row and page is keyed
  by `(workspace_id, project_id, path)`, resolved from the caller's cwd,
  a `.ai-memory.toml` marker file, or explicit scope arguments.

## Technology stack

- **Rust edition 2024, toolchain 1.95** (pinned in `rust-toolchain.toml`),
  workspace resolver 3. The authoritative workspace version is
  `workspace.package.version` in `Cargo.toml`.
- **Async runtime:** `tokio` (full features).
- **MCP/HTTP:** `rmcp` 3.13 (server SDK; MCP 2026-07-28 plus the legacy
  initialize handshake) + `axum` 0.8 for MCP HTTP, hooks,
  admin, `/api/v1`, and the built-in `/web` UI; `tower` / `tower-http`.
- **Store:** `rusqlite` (bundled SQLite, backup API), `refinery`
  migrations, FTS5, `parking_lot`.
- **Wiki:** atomic markdown writes (tmp + rename + fsync),
  event-driven `notify` watcher, `git2` with vendored libgit2
  checkpoints.
- **LLM:** typed providers in `ai-memory-llm` behind `LlmProvider` /
  `Embedder` traits; `reqwest` (rustls) for provider HTTP.
- **Config:** `figment` (TOML + `AI_MEMORY_*` env); CLI via `clap` 4
  derive; `clap_complete` for shell completions.
- **Auth/secrets:** `secrecy`, `subtle` (constant-time compare),
  `getrandom`, `base64`, `sha2`.
- **Time/IDs:** `jiff`, `uuid` (v4/v5/v7).
- The build is self-contained (bundled SQLite, vendored libgit2); only a
  standard C toolchain is needed.

Workspace lints (`Cargo.toml`): `unsafe_code = "forbid"`,
`missing_docs = "warn"`, all default clippy lints at warn. Release
profile: thin LTO, `codegen-units = 1`, stripped symbols.

## Repository layout

```
crates/
├── ai-memory-core/        domain types, errors, ids. NO IO.
├── ai-memory-store/       SQLite + writer actor + reader pool + decay math.
├── ai-memory-wiki/        atomic markdown writes, file watcher, git.
├── ai-memory-mcp/         rmcp transport + tool router + admin routes.
├── ai-memory-hooks/       payload schemas, sanitizer, /hook ingress.
├── ai-memory-llm/         provider auth boundary + LlmProvider / Embedder traits.
├── ai-memory-consolidate/ Karpathy ingest / lint / sweep / auto-improve pipeline.
├── ai-memory-web/         read-only /web UI and /api/v1 JSON routes.
├── ai-memory-workstream/  read-only native transcript + launch adapters (`ai-memory run`).
├── ai-memory-test-support/ shared test helpers (dev-dependency only, no test binary).
└── ai-memory-cli/         `ai-memory` binary entry point + thin HTTP subcommands.
evals/                     live A/B harness; workspace member, not shipped.
companions/ai-memory-importer/  standalone OMC, external-conversation, agentmemory, claude-mem, and local document importer; NOT a root
                           workspace member — build/test it with
                           `--manifest-path companions/ai-memory-importer/Cargo.toml`.
companions/ai-memory-client/    capture-privacy helpers shared by relay + importer; own workspace.
companions/ai-memory-relay/     durable external-lifecycle event relay (POST /hook/batch); own workspace.
companions/ai-memory-wikisync/  team-wiki git sync through the public MCP tools; own workspace.
companions/ai-memory-macos/     Swift menu bar wrapper; NOT a root workspace member —
                           `swift test --package-path companions/ai-memory-macos`
                           and `./companions/ai-memory-macos/build.sh`.
companions/ai-memory-ts/        optional TypeScript client SDK (npm, Node 22+); NOT a workspace
                           member and never shipped with the server.
companions/ai-memory-desktop/   Tauri v2 desktop installer (plain HTML, no npm) that installs the
                           binary and runs `setup --web` in a window; own workspace.
companions/ai-memory-hermes/    first-party Hermes memory-provider plugin (Python, httpx) that talks
                           to a remote server over `/api/v1` + `/hook`; NOT a workspace member —
                           `ruff check . && pytest` under `companions/ai-memory-hermes/`.
hooks/                     per-agent lifecycle hook bundles (shell/native).
plugins/                   generated Claude Code + Codex marketplace plugins (catalogs in
                           `.claude-plugin/`, `.agents/plugins/`); edit the templates in
                           `crates/ai-memory-cli/templates/plugin/` and re-run
                           `ai-memory render-plugins --out .` — a test fails on drift.
bin/                       host wrapper scripts (`ai-memory`, `deploy`, `release`).
install.sh                 two-command native install, step one (release asset).
INSTALL_FOR_AGENTS.md      how an AI agent installs ai-memory for its user.
docker/                    Dockerfile, compose files, TLS proxy templates.
packaging/                 AUR/RPM/Scoop/systemd/launchd/sysusers/tmpfiles/env native packaging assets.
nix/, flake.nix            Nix package + NixOS module.
scripts/                   packaging checks, hook installer, acceptance scripts.
tests/                     e2e smoke (`e2e/handoff_smoke.sh`), hook shell tests, fixtures.
docs/                      architecture, design decisions, install/deploy/usage guides.
```

## Test tiers

`cargo t` and `cargo tf` are aliases in `.cargo/config.toml` for
`cargo nextest run` under the `default` and `full` profiles of
`.config/nextest.toml`. Run them from the repo root. `cargo t` builds the
workspace's default members, which is every shipped crate; the evals harness
is two more test binaries that only `cargo tf`, the pre-push hook, and CI
build (`--workspace`). Linux and macOS CI run `cargo nextest run --workspace
--all-targets --profile ci`: every tier like `cargo tf`, no retries, a
10-minute hang kill. Without nextest, `cargo test --workspace --all-targets`
covers the same tests, slower, no tiers.

Every test binary is a link and, on macOS and Windows, a first-run malware
scan, so each crate gets at most one (the CLI two: its lib and `tests/suite`,
whose tests run the built executable). Other crates' integration tests compile
into the lib's own harness and cost no extra binary.

Windows CI runs `cargo test --workspace --all-targets`. Neither that nor
nextest runs doctests, so CI also runs `cargo test --workspace --doc` for
doc-comment code blocks.

**Pre-push hook.** `scripts/install-git-hooks.sh` (from Git Bash on Windows)
installs a hook that runs the full tier before every push and only touches
its own marked block in `.git/hooks/pre-push`. Bypass a work-in-progress
push with `git push --no-verify`.

## Why the testing rules exist

The incidents behind three rules in `AGENTS.md`:

- *Design the upgrade path.* The switch from folder-name to git-remote project
  names split five projects on one server, and the only symptom was
  `409 managed run is not active` (#1993).
- *A changed default reaches every consumer.* 3.0.0's token-file default broke
  three of them that no test exercised with it (#1283, #1284, #1288).
- *Third-party behavior is modeled from its docs.* A one-case model of the
  import rules shipped in #1297 and had to be redone in #1298.

## Config keys

- **A new config key is documented in the same change, in two places.** Any key ai-memory accepts from `config.toml` (a `Config` field or a settings struct, whichever crate owns it) lands with (1) a commented entry in `crates/ai-memory-cli/templates/config.default.toml`, following the template's grammar (top-level keys above the first table, indented examples for credential or Option-typed keys, `[auth]` last; the two `the_shipped_default_config*` tests must pass), and (2) a row in `docs/config-properties.md`: key, default, env equivalent, one-line purpose. Env-only settings stay out of both; the `[auth]` keys `ai-memory init` appends itself stay out of the template and appear in `docs/config-properties.md` marked as init-managed. A config change that skips either file is incomplete.

## MCP tool surface

- **MCP tool surface changes** require updating `MEMORY_INSTRUCTIONS`,
  `ai_memory_core::SNIPPET_BODY`, README/docs tool references, and the
  regression tests asserting every tool appears in both prompt surfaces.
  They also
  update the TypeScript SDK in `companions/ai-memory-ts` in the same change:
  the schema snapshot (`npm run schema:update`), the wrapper or its
  classification in `companions/ai-memory-ts/src/coverage.ts`, types, tests and docs. The SDK's
  schema drift test in CI fails until they do. Changes to the `/api/v1`
  routes the SDK wraps follow the same rule, enforced by its integration
  tests.

## Web UI assets

- **Regenerating the web stylesheet.** `TAILWIND_BUILD=1 cargo build -p
  ai-memory-web` downloads the pinned Tailwind CLI and rewrites
  `static/tailwind.css`; commit the result. CI regenerates it on Linux and
  fails if the committed file is stale, so nothing else needs the download.
- **Management console.** Its askama templates and plain POST form adapters
  live in `ai-memory-web`. Follow [`docs/management-ui.md`](management-ui.md)
  for feature-enabled checks. Regenerate the vendored Tailwind stylesheet
  when changing templates or styles; no JavaScript toolchain is needed.

## Companions

Root `--workspace` commands cover none of these.

- Run each Cargo companion separately (`ai-memory-client`,
  `ai-memory-importer`, `ai-memory-relay` and `ai-memory-wikisync`):
  `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`
  and `cargo test --locked`, each with
  `--manifest-path companions/<name>/Cargo.toml`. CI also builds the relay
  and runs `uv run --no-project python tests/e2e/external_relay_smoke.py`
  against the real server. Root `--workspace` commands cover none of them.
- Run the macOS menu bar companion separately:
  `swift test --package-path companions/ai-memory-macos`
  (plus `./companions/ai-memory-macos/build.sh` to stage `AI Memory.app`).
  Root `--workspace` commands do not cover it.
- Run the desktop installer separately (Linux needs the `webkit2gtk-4.1`,
  `gtk3`, `librsvg` and `libsoup3` development packages): `cargo fmt --check`,
  `cargo clippy --locked --all-targets -- -D warnings` and `cargo test
  --locked`, each with `--manifest-path companions/ai-memory-desktop/Cargo.toml`.
  `.github/workflows/desktop.yml` runs them on a pull request that touches it
  and builds unsigned installers on dispatch.
- Run the TypeScript SDK separately, from `companions/ai-memory-ts`:
  `npm ci --ignore-scripts`, `npm run check` (typecheck, unit tests, schema
  and generated-docs checks, TypeDoc) and
  `AI_MEMORY_BIN=../../target/debug/ai-memory npm run test:integration`
  (real server, schema drift test, examples). npm tooling and its lockfile
  stay inside that directory; nothing in the core workspace or the server
  distribution depends on Node.
- Run the Hermes memory-provider plugin separately, from
  `companions/ai-memory-hermes`: `ruff check .` and `pytest` (unit tests over a
  stubbed `httpx` transport, no binary needed), plus
  `AI_MEMORY_BIN=../../target/debug/ai-memory pytest -m integration` against a
  real server. Its `scope.py` ports the native clients' project resolution, so a
  change to marker walking, home routes, remote normalization or naming changes
  it too; the shared fixtures and the integration tests fail until it does.
  `.github/workflows/hermes.yml` runs `ruff check .` and the unit `pytest` suite
  on a pull request that touches it or `crates/ai-memory-core/fixtures/`, and
  the `test` job in `ci.yml` runs the integration tests, with the tool versions
  pinned by the committed `uv.lock` (`uv run --locked --extra dev ...`; refresh
  it with `uv lock --upgrade`). It is Python with one
  dependency (`httpx`); nothing in the core workspace or the server
  distribution depends on it. It has its own version and is published to PyPI
  separately, by dispatching `.github/workflows/hermes-publish.yml` from `main`
  (steps in the plugin's README; publishing needs the user's explicit approval).

## Platform notes

- **All.** `target/` grows without bound: every edit to a shared crate leaves
  the previous copy of each 100-180 MB test binary behind (seen at 157 GiB).
  Run `cargo clean` in the checkout you build in when it grows (weekly is
  plenty; the next build takes a few minutes). For stale worktrees and extra
  `CARGO_TARGET_DIR`s, `cargo install cargo-clean-all --locked` once, then
  `cargo clean-all --keep-days 7 <dir>` lists every target directory under
  `<dir>` not built in the last week and deletes them after you confirm. It
  removes whole target directories, so it never trims the one you are
  actively building. (`cargo-sweep`, which this note used to recommend, is
  unmaintained.) Give rust-analyzer its own target dir
  (`rust-analyzer.cargo.targetDir = true`) so a save-triggered check never
  holds the lock a `cargo t` is waiting on.
- **macOS.** `SSL_CERT_FILE=/etc/ssl/cert.pem cargo t` stops reqwest
  re-reading the Keychain in every test process (workspace test time 75s to
  41s); leave it unset if you rely on a private CA in your login Keychain.
  After a `cargo clean`, `touch target/.metadata_never_index` keeps Spotlight
  off the build artifacts.
- **Windows, GNU toolchain.** Two per-machine fixes, each worth about 2x on
  the loop. mingw's `ld` is ~3x slower than the lld the toolchain ships; in
  `~/.cargo/config.toml`:

  ```toml
  [target.x86_64-pc-windows-gnu]
  rustflags = ["-C", "link-arg=-fuse-ld=lld",
               "-C", "link-arg=-B<sysroot>/lib/rustlib/x86_64-pc-windows-gnu/bin/gcc-ld"]
  ```

  with `<sysroot>` from `rustc --print sysroot`, forward slashes. And Defender
  scans every freshly linked binary on first run (~1.7s each, which nextest
  pays serially for all 11 before the first test starts); from an elevated
  PowerShell: `Add-MpPreference -ExclusionPath "$PWD\target", "$HOME\.cargo",
  "$HOME\.rustup"`.

## Shell checks and CI workflows

- Shell-level checks: `tests/hooks/test_lib.sh`,
  `tests/hooks/test_plugin_launcher.sh`, `tests/install_sh.sh`,
  `tests/e2e/handoff_smoke.sh`, `tests/wrapper_upgrade.sh`,
  `tests/e2e/external_relay_smoke.py`, `scripts/check-native-packaging.sh`,
  `scripts/check-nix-packaging.sh` (Nix flake output),
  `scripts/onboarding-acceptance.sh` (clean home to first returned memory),
  `scripts/check-changelog-sections.sh` and
  `scripts/check-changelog-frozen.sh origin/<base>`.
- `.github/workflows/macos-app.yml` builds and tests the Swift companion on
  a `macos` / `full-ci` PR label or dispatch.
- `.github/workflows/nix.yml`: path-filtered PRs always run `x86_64-linux`
  (package + NixOS module eval / sandbox-parity). `aarch64-darwin` and the
  privileged NixOS container smoke run on schedule, `workflow_dispatch`, or
  a PR labelled `nix` / `full-ci`.
- CI additionally runs `cargo build --release --bin ai-memory` on
  Linux/macOS, a Docker image smoke test, `cargo audit` (with the ignores
  listed in `ci.yml`), and differential gitleaks scanning.
  `.github/workflows/secret-scan.yml` runs the separate weekly/manual
  full-history gitleaks scan.
- **CodeQL** runs from `.github/workflows/codeql.yml` (advanced setup, not
  GitHub's default setup). Before upload it drops the three name-based Rust
  queries (`cleartext-logging`, `cleartext-transmission`,
  `hard-coded-cryptographic-value`) on test code only: `tests/` directories,
  the test-support crate and `#[cfg(test)]` modules. Production code keeps every
  query; a session id or username printed there goes through the log-barrier
  helpers in `.github/codeql/extensions`. Run the filter's own tests with
  `python3 -I -m unittest discover -s .github/codeql`.
- **Windows runs in its own workflow** (`.github/workflows/windows.yml`):
  nightly, on dispatch, and automatically on any PR touching the
  platform-sensitive paths in its `changes` filter (the wiki, store and
  hooks crates, `install_hooks.rs`, `hooks/`, `tests/hooks/`, `bin/ai-memory.ps1`
  and the packaging fixtures that run it). It is the only
  place `#[cfg(windows)]` tests run, and it is ~4x slower than the same tests
  on Linux — keeping it out of `ci.yml` is what holds PR feedback near the
  eight minutes the gating jobs take. **Add the `windows` label** to force a
  run on a PR outside those paths that still touches path handling, file
  locking or git plumbing. `ci.yml`'s `windows-cross` job cross-builds every
  target, `#[cfg(windows)]` tests included, on every PR (it does not run
  them). The Windows Rust test job stays on plain
  `cargo test`: nextest, partitioning across runners, and a Dev Drive were
  each measured there and none beat it.

## Documentation map

- [`docs/ARCHITECTURE.md`](ARCHITECTURE.md) — operational map: data
  flow, crate breakdown, schema, invariants, config reference.
- [`docs/config-properties.md`](config-properties.md) — every TOML key
  with its default, env equivalent, and a one-line purpose.
- [`docs/design-decisions.md`](design-decisions.md) — full v1 spec
  and milestone plan.
- [`docs/install.md`](install.md) — installation cookbook for every
  supported agent client.
- [`docs/cookbook.md`](cookbook.md) — task-oriented cheat sheet: "I want
  to do X" → how (recall, durable rules and must-read docs, importing a
  knowledge base, retention, two agents working together, several accounts or
  an external launcher via `run --env`, the Mac app, CLI, troubleshooting).
- [`docs/comparison.md`](comparison.md) — fair, user-facing comparison
  against other memory tools (camps, migration notes, how the field validates
  the file-first/pages-over-facts approach). Analysis behind it:
  `research-2026-landscape.md`.
- [`docs/competitive-parity.md`](competitive-parity.md) — self-critical
  internal audit: per-competitor migration-worthiness (do we do the basics +
  add enough to justify switching?), the "did we copy without improving?"
  borrowed-ideas verdicts, and documented gap-fill recommendations.
- [`docs/security-boundaries.md`](security-boundaries.md) — inventory of
  every isolation/security guard and the test that bites if it is removed.
- [`docs/external-lifecycle.md`](external-lifecycle.md) — the relay and
  external lifecycle event contract.
- [`docs/lifecycle-ops.md`](lifecycle-ops.md) — read before touching
  purge/rename/backup/restore/reset/reindex/restore-page.
- [`docs/localization.md`](localization.md) — interface languages, the
  translation boundary, and the Fluent catalog rules; read before adding CLI or
  web text.
- [`docs/auto-improvement-loop.md`](auto-improvement-loop.md) —
  learning-loop design, approval gates, curator boundaries.
- [`docs/users.md`](users.md) — multi-user attribution and the
  four-rung auth ladder.
- [`docs/managed-workstreams.md`](managed-workstreams.md) —
  `ai-memory run` cross-harness continuity.
- [`docs/agent-messaging.md`](agent-messaging.md) — cross-project
  agent-to-agent inbox/queue and the on-start hot-context notice.
- [`docs/cross-project-profile.md`](cross-project-profile.md) —
  cross-project operator profile delivered as defaults below repository rules.
- [`docs/local-embeddings.md`](local-embeddings.md) — in-process Candle
  embedding models (`all-MiniLM-L6-v2`, `multilingual-e5-small`,
  `bge-small-en-v1.5`), SHA-256 pins, and offline pre-seeding.
- [`docs/okf.md`](okf.md) — Open Knowledge Format (OKF v0.3) bundle
  layout, field mapping, and export behavior.
- [`docs/companion-crates.md`](companion-crates.md) — boundary for
  optional companion projects (e.g. the importer).
- [`docs/desktop/`](desktop/) — research notes and phased plan for
  GUI/desktop-app support (Claude Desktop, Codex desktop, Antigravity IDE,
  ChatGPT/Grok desktop, Zed): verified per-app mechanics, capture/dedup
  design, installer + CLI coexistence. Reconciles RFC #878; read before
  any desktop-capture or tray/installer work.
