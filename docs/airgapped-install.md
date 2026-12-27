# Air-gapped / offline install

Corporate IT-security review commonly asks for a documented offline
installation path before approving a dev tool. ai-memory's build and
runtime are already close to air-gap-friendly by design. This page collects
what the docs already say elsewhere into one answer; it does not add a new
mode.

## Build from prepared sources

The build includes SQLite and libgit2 through its Cargo dependencies. Prepare
the Rust toolchain specified in [`rust-toolchain.toml`](../rust-toolchain.toml)
and a standard C toolchain for the offline host. From the checkout root on a
connected machine, vendor the dependency sources:

```bash
cargo vendor --locked > vendored-sources.toml
```

Merge the generated `[source]` entries into `.cargo/config.toml`, keeping the
existing aliases. Transfer the checkout with `Cargo.lock`, `vendor/`, and the
updated `.cargo/config.toml`. From the transferred checkout, build the CLI
using the vendored sources:

```bash
cargo build --locked --offline -p ai-memory-cli --bin ai-memory
```

For details on the generated configuration, see the
[`cargo vendor` reference](https://doc.rust-lang.org/cargo/commands/cargo-vendor.html).

If you'd rather not build at all, tagged GitHub Releases publish prebuilt
binaries for Linux (`linux/amd64`, `linux/arm64`), macOS
(`ai-memory-macos-aarch64.tar.gz`, `ai-memory-macos-x86_64.tar.gz`), and
Windows (`ai-memory-windows-x86_64.zip`, `ai-memory-windows-aarch64.zip`), each with a SHA-256 checksum
(`SECURITY.md`, "Published executable integrity"). Download once on a
network-connected machine, verify the checksum, and transfer the artifact
into the air-gapped environment.

## Runtime: no network calls unless you configure one

Covered in full in [`DATA_HANDLING.md`](../DATA_HANDLING.md), summarized
here: ai-memory has no telemetry, analytics, or phone-home behavior. The
server, CLI, and lifecycle hooks run entirely against the local data
directory. The things that make a network call are the ones you explicitly
configure, plus one default: the local embedding model download described
below, which fires on the first start when `embedding_provider` is unset,
unless the files are pre-seeded.

For keyword search without model files, set `embedding_provider = "none"` in
`config.toml` and leave `reranker` unset.

- **A cloud LLM/embedding provider**, if you want AI-assisted consolidation,
  search, or provider-based embeddings. Skip this and use the `local`
  embedding provider (below) to stay fully offline.
- **`capture_assistant`** and **`AI_MEMORY_RERANKER=llm`** or
  **`AI_MEMORY_RERANKER=decisions-choice`** (direct to OpenAI) or
  **`AI_MEMORY_RERANKER=gemini-decisions`** (direct to Google Gemini Decisions) or
  **`AI_MEMORY_RERANKER=rerank-api`** (to the configured `[rerank_endpoint]`),
  all off by default; see `DATA_HANDLING.md`. Opt-in **`AI_MEMORY_RERANKER=local`**
  (alias `hs-rerank-1`) sends no queries or snippets off-host and only fetches
  its pinned model bundle once unless pre-seeded below.

## Local embeddings and local reranking without a network dependency

For semantic search without a cloud API key or a self-hosted inference
server, set the embedding provider to `local`
([`docs/local-embeddings.md`](local-embeddings.md)). On first use it fetches
three model files into `<data_dir>/models/<dir>/` — the default
`all-MiniLM-L6-v2` (~87 MB total, Apache-2.0) in `all-MiniLM-L6-v2/`,
`intfloat/multilingual-e5-small` (~470 MB total, MIT, for non-English
wikis) in `multilingual-e5-small/`, or `BAAI/bge-small-en-v1.5` (~128 MB
total, MIT, higher-recall English) in `bge-small-en-v1.5/` — each checked
against a sha256 pinned in source so a tampered or drifted file fails with
an error instead of loading. Opt-in local cross-encoder reranking
(`reranker = "local"`, alias `hs-rerank-1`) uses the same mechanism for
`hindsight-ai/hs-rerank-1` (~250 MB total, MIT) under `<data_dir>/models/hs-rerank-1/`.

For offline embedding or reranking, download `model.safetensors`,
`tokenizer.json`, and `config.json` on a connected machine and place them in the
model's directory before first start. Find the pinned embedding URLs in
[`docs/local-embeddings.md`](local-embeddings.md#the-model-files). For reranking,
download from the pinned revision and place the files in
`<data_dir>/models/hs-rerank-1/`.
[`hs-rerank-1` at the pinned revision](https://huggingface.co/hindsight-ai/hs-rerank-1/tree/6bc7caf42bfcd5873ed76309cd0785cb1f550f51)

The loader verifies the pre-seeded files against the pinned checksums.
Embeddings and local reranking then run on the host through Candle.

## What still needs a decision from you

- **git remote sync**, if you use it to push the wiki repository somewhere,
  is your own channel to secure (`SECURITY.md`, "Remote sync security";
  out of scope for ai-memory itself). [`docs/backup.md`](backup.md) has a
  worked example of the rsync + `git push` pattern with the appropriate
  secret and derived-state exclusions.
- **Update/patch delivery** in an air-gapped environment is manual: pull a
  new release and checksum on a connected machine, then transfer it in,
  the same as the initial install.

## Related documents

- [`DATA_HANDLING.md`](../DATA_HANDLING.md): what leaves the host and when.
- [`docs/local-embeddings.md`](local-embeddings.md): embedding provider
  choices, including the offline path in detail.
- [`docs/deploy.md`](deploy.md): Docker/homelab deployment pattern.
- [`SECURITY.md`](../SECURITY.md): release integrity and threat model.
