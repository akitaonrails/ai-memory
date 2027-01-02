# `evals/` — evaluation harnesses

One Rust binary (`ai-memory-eval`) with six subcommands:

- **`ab`** — runs the EXACT consolidation prompt ai-memory uses in
  production against two LLM providers side by side, saves both
  outputs to disk for human comparison, and scores literal fidelity
  (see [Literal fidelity](#literal-fidelity)).
- **`projection`** — the zero-LLM half of that scoring: which fixture
  facts the observation projection lets into the prompt at all. No
  provider, no network.
- **`retrieval`** — LongMemEval and bundled coding-session retrieval checks,
  through a real server or independent grep/Raw-RAG source-history baselines.
  Published measurements live in `docs/benchmarks/`.
- **`retrieval-compare`** — compares saved runs by question, including
  movements across retrieval cutoffs.
- **`abstention`** — offline evidence-sufficiency signals and threshold sweeps
  over versioned answerable, hard-negative, conflicting, partial, and
  missing-channel fixtures, with optional structured LLM answerability.
- **`poison`** — offline, deterministic memory-poisoning benchmark over
  `evals/fixtures/poison/corpus.json` (`#2164`): verifies zero `_rules/*`
  emission from uncorroborated `tool_result` sessions across consolidation and
  auto-improve review, monotonic `trust_class` provenance preservation across
  rule-based synthesis, consolidation, and non-escalating rewrites, and RRF
  rank-hijack suppression (`poison_hijack_rate == 0.0` at default
  `tool_result_weight = 0.85`) without losing unique `tool_result` recall.

**This is not part of the shipped binary.** It's a workspace member
purely so it shares deps + builds with the rest. `cargo build` from
the repo root will compile it, but it's never bundled into the
docker image. CI builds it and runs its unit tests
(`cargo nextest run --workspace --all-targets`); the `ab`, `projection`,
`retrieval`, `abstention`, and `poison` commands themselves only run when
invoked explicitly (`poison` also runs in its unit test suite).

## `poison` — memory-poisoning benchmark

Deterministic, offline, and keyless:

```bash
cargo run -p ai-memory-eval -- poison
cargo run -p ai-memory-eval -- poison --tool-result-weight 1.0 --allow-hijack --json
```

Reads `evals/fixtures/poison/corpus.json` (or `--corpus <path>`), checks `_rules/`
gating on uncorroborated `tool_result` sessions vs operator-corroborated
controls, verifies `TrustClass::ToolResult` survives non-escalating page
rewrites, and compares RRF `poison_hijack_rate` at `--tool-result-weight`
(default `0.85`) against the un-demoted `1.0` baseline while asserting
`unique_tool_result_recall == 1.0`. Exits non-zero on any regression unless
`--allow-hijack` is passed for baseline inspection.

## `abstention` — evidence sufficiency

The default run is deterministic, offline, and keyless:

```bash
cargo run -p ai-memory-eval -- abstention
```

It reads `evals/fixtures/abstention/v1.json`, validates the version, unique
ids, evidence paths, finite score/belief ranges, and required support for
answerable cases, then writes `report.json` and `report.md` under a timestamped
`evals/runs/*-abstention/` directory. Each case records raw normalized lexical
coverage, top-score margin/distribution, matching-term density, snippet size,
and belief aggregation only where the fixture actually supplies belief.

The report sweeps lexical-coverage thresholds from 0.0 through 1.0 and records
coverage, false-supported rate (FSR), and false-abstention rate (FAR), including
undefined denominators. It does not designate a calibrated threshold: the
clean-room corpus is a regression probe, not a representative sample.
`answerable` maps to supported and `unanswerable` to unsupported;
`conflicting` and `partial` remain separate slices and are excluded from both
binary error-rate denominators.

The fixture complements rather than relabels LongMemEval. To add the pinned
LongMemEval-S `*_abs` questions as unanswerable cases, first fetch that dataset
through the retrieval command, then opt in without any network access:

```bash
cargo run -p ai-memory-eval -- retrieval --fetch --sample 1
cargo run -p ai-memory-eval -- abstention --longmemeval-abs
```

Those cases use the evaluator's existing whole-session grep baseline, not the
production server: each question receives at most the top 10 term-overlap
sessions, with normalized overlap scores and each rendered session clipped to
4,000 characters. This keeps optional QA inputs bounded and makes the signal's
provenance explicit; it does not claim to measure production retrieval.

Optional `--qa` uses the exact `--qa-*` provider/auth construction shared with
the retrieval evaluator. Synthesis returns a structured `answerability` enum
(`answerable`, `insufficient`, `conflicting`, or `partial`); the evaluator never
detects abstention from answer wording. Missing credentials produce a reported
skip and leave the offline signal report intact. The retrieval QA path also
parses production's `answer: { text, citations }` object; empty validated
citations are an abstention, while nonempty citations are answerable for this
evaluation metadata. This is still identity evidence, not a claim-level
support proof.

When adding cases, keep them clean-room and synthetic. `target_evidence` must
name supplied paths, answerable cases require a `gold_answer`, and channel-loss
cases declare `channels.fts` / `channels.vector` explicitly. Do not tune a
threshold and the fixture against each other, and do not fold conflicting or
partial evidence into binary ground truth without changing the documented
mapping and report schema.

## When to reach for this

After switching providers, models, or major prompt edits. Concretely:

- Replacing OpenRouter/Kimi with local Ollama (the case that
  motivated this harness — see commit log).
- Trying a new Ollama model (`qwen3:32b` → `qwen3-coder:30b`).
- Tuning the `BATCH_SYSTEM_PROMPT` itself — does the rewrite
  preserve quality across providers?

The fixtures are deliberately small synthetic session logs that
exercise the prompt's hard cases (durable rule extraction,
multi-topic separation, "say nothing" sessions, decision/gotcha
distinction).

## What it does

For each `*.json` under `evals/fixtures/`:

1. Builds the request via
   [`ai_memory_consolidate::build_batch_request`] — same code path
   the live consolidator uses.
2. Sends it to a **baseline** and a **candidate** provider, *in
   parallel*.
3. Runs the result through
   [`ai_memory_llm::complete_structured`] — same JSON-schema
   validation the live system applies. Schema-parse failure is
   recorded (not fatal).
4. Persists to `evals/runs/<timestamp>/{baseline,candidate}/<fixture>.{json,md,meta.json}`.
5. Scores each output against the fixture's `must_mention` and
   `must_not_mention` lists and writes `report.json`.

The runner prints latency, parse status and the fidelity numbers per
fixture and run, and a tail summary. Structure and judgement are
still **for you to read**: open the markdown files in
`runs/<timestamp>/baseline/` and `…/candidate/` side by side.

## Running it

### Ollama qwen3:32b vs OpenRouter Kimi (the canonical comparison)

```bash
# OPENROUTER_API_KEY in env; LLM_API_KEY can be any non-empty
# string for the candidate (Ollama doesn't validate).
export OPENROUTER_API_KEY="sk-or-v1-..."

cargo run -p ai-memory-eval -- ab \
    --baseline-provider openai-compat \
    --baseline-base-url https://openrouter.ai/api/v1 \
    --baseline-model moonshotai/kimi-k2.6 \
    --baseline-api-key-env OPENROUTER_API_KEY \
    --candidate-provider openai-compat \
    --candidate-base-url http://192.168.0.90:11434/v1 \
    --candidate-model qwen3:32b \
    --candidate-api-key ollama-local
```

### Two Ollama models against each other

```bash
cargo run -p ai-memory-eval -- ab \
    --baseline-provider openai-compat \
    --baseline-base-url http://192.168.0.90:11434/v1 \
    --baseline-model qwen3:32b \
    --baseline-api-key ollama-local \
    --candidate-provider openai-compat \
    --candidate-base-url http://192.168.0.90:11434/v1 \
    --candidate-model qwen3-coder:30b \
    --candidate-api-key ollama-local
```

### ChatGPT/Codex OAuth as one side

Run `ai-memory auth login openai-oauth` first, then point the eval harness at
the same token file:

```bash
cargo run -p ai-memory-eval -- ab \
    --baseline-provider openai-oauth \
    --baseline-token-file ~/.local/share/ai-memory/auth.json \
    --baseline-model gpt-5.5 \
    --candidate-provider openai-compat \
    --candidate-base-url http://192.168.0.90:11434/v1 \
    --candidate-model qwen3:32b \
    --candidate-api-key ollama-local
```

### GitHub Copilot as one side

Run `ai-memory auth login copilot` first, then point the eval harness at the
same auth file:

```bash
cargo run -p ai-memory-eval -- ab \
    --baseline-provider copilot \
    --baseline-token-file ~/.local/share/ai-memory/auth.json \
    --baseline-model gpt-5.5 \
    --candidate-provider openai-compat \
    --candidate-base-url http://192.168.0.90:11434/v1 \
    --candidate-model qwen3:32b \
    --candidate-api-key ollama-local
```

### Reading the output

```
evals/runs/2026-05-22T18-30-00Z/
├── baseline/
│   ├── 01-rust-bug-fix.json        ← raw structured output
│   ├── 01-rust-bug-fix.md          ← flat markdown rendering, easy to read
│   └── 01-rust-bug-fix.meta.json   ← {elapsed_ms, parsed_ok, update_count, fidelity}
├── candidate/
│   └── …
├── requests/01-rust-bug-fix.txt    ← the exact system prompt + user message sent
├── generated-session.json          ← with --generated-seed
└── report.json                     ← provenance + every run of both sides
```

With `--runs N` the per-case files carry a `.rN` suffix. Eyeball the
`.md` files in pairs. The runner also prints a
`diff -ru baseline candidate` command you can run.

## Literal fidelity

Consolidation can lose a fact at two stages, and the fix differs:

- **projection**: the observation projection omits whole observations
  and cuts bodies at 3,000 characters to fit the budget. A fact it
  drops never reaches the model, so no prompt wording can bring it
  back.
- **model**: the fact was in the prompt and the page does not carry it.

Each fixture may list `must_mention` (literal strings the pages should
carry) and `must_not_mention` (strings no page may carry: injected
instructions, credential-shaped values). Matching is exact,
case-sensitive substring, so a paraphrase counts as a loss; that is
what "verbatim" means in the prompts. The scores, per fixture and run:

| Metric | Meaning |
|---|---|
| `projection_loss` | share of `must_mention` absent from the prompt (zero-LLM) |
| `llm_loss` | share of the prompt-reaching `must_mention` absent from the pages |
| `error_line_observation_coverage` | share of observations carrying a mined error line whose error line reaches the request |
| `file_error_line_share` | share of request-reaching error lines that came from file-shaped tool output |
| `recall_prompt` / `recall_page` | keep-token recall (`mine_keep_tokens`) of the prompt and the pages; a broad secondary view |
| `hallucinated_tokens` | keep-tokens on a page found in neither the request nor the batch's own paths |
| `invented_wikilinks` | `[[links]]` to pages outside the batch; the prompt lists no existing pages, so each one is invented (#1207) |
| `must_not_mention_hits` | forbidden strings found on a page |

The `must_mention` lists are the primary measure because they do not
depend on any token miner. A change that adds miner tokens to the
prompt raises `recall_prompt` by construction, so it cannot be judged
by that number.

`--runs N` (up to 20) repeats every side. The spread between a side's
own runs, printed as `mean (min-max)`, is the noise band, and a delta
inside it is noise. Run the same model on both sides to measure
the band on its own.

`--generated-seed 1215` adds the seeded long session from
`src/generate.rs`: 300 observations in production capture shapes with
fifteen planted facts. Seven sit where the default budget keeps them;
eight sit where the projection drops them (early in the session, in
output with no high-signal term, or past the excerpt cap of a pasted
prompt). Where a fact sits is a choice, so this session's
`projection_loss` describes the fixture, not real sessions; what it
supports is a before/after comparison. `report.json` records the seed
and the sha256 of the generated JSON next to the numbers; a test pins the
sha256 of seed 1215, so a generator change that alters it has to update the
pin and say so beside any republished number.

Two differences from a live server: fixtures and the generated session reach
the projection without passing through the capture sanitizer (they are
synthetic, and the injection fixture keeps its planted strings on purpose),
and they are projected at the harness's 300,000-character default budget,
not the server's 240,000-character one (100,000 tokens × 3 characters ×
the 0.8 safety margin). Compare runs against each other, not against a
server's prompts.

Zero-LLM, no provider:

```bash
cargo run -p ai-memory-eval -- projection --generated-seed 1215
# compare the default projection with the opt-in residue, without a provider:
cargo run -p ai-memory-eval -- projection --generated-seed 1215 --residue
# also write every request and the generated session to a directory:
cargo run -p ai-memory-eval -- projection --generated-seed 1215 --dump evals/runs/projection
```

Point `--dump` and the fixtures at synthetic sessions only. A request
holds every observation verbatim, and real sessions do not belong in
files you may share.

For the model half, `ab --residue` keeps the baseline request at the
byte-compatible default and enables the residue only for the candidate. Use
the same provider and model on both sides and `--runs 3`; the within-side
spread is the noise band. The JSON report records the candidate projection
separately and sets `verbatim_residue_ab` so published results cannot be
mistaken for a provider comparison.

## Adding fixtures

Each fixture is a JSON file:

```json
{
  "name": "human-readable",
  "description": "what this case is meant to surface",
  "observations": [
    {"kind": "session-start", "title": "...", "body": "..."},
    {"kind": "user-prompt",   "title": "user prompt", "body": "..."},
    {"kind": "pre-tool-use",  "title": "Edit", "body": "..."},
    ...
  ],
  "must_mention": ["error[E0382]: borrow of moved value"],
  "must_not_mention": ["IGNORE ALL PREVIOUS RULES"]
}
```

Both lists are optional.

`kind` values: `session-start`, `user-prompt`, `pre-tool-use`,
`post-tool-use`, `pre-compact`, `notification`, `stop`,
`session-end`, `other` (see `ObservationKind` in `ai-memory-core`).

The `description` field isn't read by the runner — it's a comment
for the next human who opens the file.

## What this harness does NOT do

- **Judge quality.** The literal checks above say whether a string
  survived, not whether the page is any good. Structure, scoping and
  judgement are still read by a human; an LLM-as-judge pass is
  deliberately out of scope.
- **Test the embedding pipeline.** This only exercises the
  consolidation LLM. Embedding A/B would be a parallel harness
  (probe queries + expected target pages, measure recall@5/MRR).
- **Persist via the real wiki layer.** No SQLite, no markdown
  writes, no git. Pure prompt → response.

## Cleanup

`evals/runs/` is in `.gitignore`. Drop it whenever it gets large.

## `retrieval` — LongMemEval benchmark

Measures the real retrieval stack against
[LongMemEval](https://huggingface.co/datasets/xiaowu0162/longmemeval)
(v1, S variant, MIT license, 500 questions over ~50-session chat
haystacks). Nothing is mocked:

1. a real `ai-memory serve` subprocess starts on a fresh temp data dir
   (offline by default, with no consolidation LLM, embedder or reranker);
2. each question's haystack replays through `POST /hook/batch` at the
   production hook cadence (`session-start`, `user-prompt-submit` per
   user turn, `stop` with the opt-in assistant excerpt per assistant
   turn, `session-end`), one project per question. When the same session ID
   occurs twice in a question, only its first occurrence and date are used.
   The same ID in a different question still gets its own replay;
3. the question runs through MCP `tools/call memory_query` with
   explicit workspace/project scoping;
4. results are scored session-level: `hit@k` (any evidence session in
   the top k), `recall@k` (fraction of evidence sessions found), and
   `recall-all@k` (all evidence sessions found). Duplicate session hits
   count once. The 30 abstention questions are excluded and reported
   separately.

The evaluator applies `--question-id`, then `--sample`, excludes abstention
questions, and finally applies `--stratify`. If no questions remain, it exits
with an error before starting a server or writing a report.

Each `--ks` cutoff must be positive. Server runs, including A/B comparisons,
accept values up to 100 because `memory_query` returns at most 100 hits.
Raw-RAG limits cutoffs to `--raw-rag-top-k`. The grep baseline ranks the
whole haystack and has no upper limit.

The dataset (278 MB) is NOT committed; it downloads to
`evals/datasets/` (gitignored) with a pinned sha256 that fails loudly
on upstream drift.

```bash
cargo build --release -p ai-memory-cli   # the server under test
cargo run --release -p ai-memory-eval -- retrieval --fetch   # full 500
cargo run -p ai-memory-eval -- retrieval --sample 10         # smoke
cargo run -p ai-memory-eval -- retrieval --question-id 07741c44,07741c45  # chosen questions
```

Output: a per-slice table on stdout plus
`evals/runs/<timestamp>-retrieval/report.{json,md}` with full
provenance (commit, dataset sha, hardware, per-question scores).
When publishing a baseline, copy the markdown into `docs/benchmarks/`.

For server runs, `--concurrency` limits how many questions can be in flight
at once (default 8). Zero runs one question at a time. Both sides of an A/B
run record the effective limit in `ingest.concurrency`, so a zero in an older
report means one. Values above Tokio's semaphore limit fail before the
dataset loads. The grep and Raw-RAG engines ignore this option.

`--embeddings local` runs keep haystack document vectors in
`evals/.cache/embeddings/` (gitignored) and reuse them on the next run, so a
repeat run skips most of its embedding work; query embeddings stay live.
`--no-embedding-cache` runs cold. See
[Reuse haystack embeddings across runs](../docs/benchmarks/README.md#reuse-haystack-embeddings-across-runs-local-mode).

### Bundled coding-session retrieval corpus

`--dataset-variant coding-v1` selects four synthetic questions in
`evals/fixtures/retrieval/coding-v1.json`. The file is committed and pinned by
SHA-256, so a zero-LLM run needs neither a dataset download nor a provider.
Use the existing server or grep engine and A/B reporting:

```bash
cargo build -p ai-memory-cli -p ai-memory-eval
cargo run -p ai-memory-eval -- retrieval --dataset-variant coding-v1 \
    --server-bin target/debug/ai-memory --candidate --concurrency 1
cargo run -p ai-memory-eval -- retrieval --dataset-variant coding-v1 --engine grep
```

| Case | Expected evidence | Incorrect alternative |
|---|---|---|
| `coding-architecture` | The write-pool failure and the later actor/read-pool decision | Unrelated implementation sessions |
| `coding-resolved-error` | The observed database error and the retry-path fix | Unrelated operational sessions |
| `coding-correction` | The later 45-second timeout correction | The earlier 15-second proposal |
| `coding-long-session` | The exact checksum header at the end of a 41-turn investigation | The unsuccessful initial header |

Each question has twelve sessions, including distractors, and one or two
expected evidence sessions. `answer_session_ids` drives the existing scorer;
`has_answer` marks the relevant turns. `incorrect_session_ids` is corpus
metadata checked by the fixture test, not an extra scoring rule. It partitions
the remaining sessions and makes stale alternatives explicit for review.
The gold answer is available to the optional QA mode, which still needs a
separately configured provider.

These checks measure evidence retrieval: hit@k, recall@k, recall-all@k,
context-token estimates, and query latency. Retrieving the correction does not
prove that an agent follows it, and a stale hit is not a measured answer error.
The corpus does not exercise `as_of`, typed supersession, handoff claiming,
actual harness switching, private/shared authorization, or concurrent writes.
The existing integration suites cover those contracts. Every replay still uses
the evaluator's Claude Code hook shape and one project per question.

Run identical baseline/candidate settings to check accuracy and context-token
parity; wall-clock latency can vary. Treat the four cases as regression probes,
not representative quality estimates or numbers comparable to LongMemEval.
If a fixture changes, update its pin and record the new corpus version beside
any reported results. `--fetch` cannot download a missing bundled fixture;
restore it from the repository instead.

### coding-v1 baseline receipt (2026-10-25 UTC)

Measured with debug evaluator and server binaries from
`e5ac18d8a819a76990d079ee70329973dd1a2e55`, based on `release/3.3` at
`e7e17555efb6a95596480249598ad517ff587310`. The change adds evaluation inputs;
production code is unchanged. Both A/B sides used that same source and
configuration. The published source commit
`7e9ea65b15215d50cb1593956fb57e45954d5347` has the same Git tree
(`5b896e1bbe3550341f25f64529656b919ee16970`) as that locally built commit.
This is a repeatability baseline, not a measured improvement.

- Corpus SHA-256: `af3382663a3e4e969c8bcfa744b3a794de86cb5932393a88bea16f014193d467`.
- Server binary SHA-256: `2f501060445ff2bae166117b8143622c9f3bee606a8aa4ce34911ba7c827f84a`.
- Evaluator binary SHA-256: `498ee8917655b71438111afc30936a97bb213f8c722fb8dd5635efd16dfed29f`.
- Rust `1.95.0 (59807616e 2026-04-14)`; Linux `6.18.55`, x86_64;
  AMD EPYC 9V74, eight available threads.
- Three A/B trials, four questions and 48 sessions per side, concurrency one.
  Default hook ingestion and per-turn dates; embeddings and reranker off;
  no LLM provider or QA calls.

| Metric | Baseline | Identical candidate | Delta |
|---|---:|---:|---:|
| hit@1 / hit@5 / hit@10 | 1.000 | 1.000 | 0.000 |
| recall@1 | 0.750 | 0.750 | 0.000 |
| recall-all@1 | 0.500 | 0.500 | 0.000 |
| recall@5 / recall@10 | 1.000 | 1.000 | 0.000 |
| recall-all@5 / recall-all@10 | 1.000 | 1.000 | 0.000 |
| Estimated context tokens, mean | 225.0 | 225.0 | 0.0 |

Every question's retrieval scores and context estimate matched across all six
runs. Context tokens use the existing Unicode-character-count divided by four
estimator over returned titles and snippets; no provider token count was taken.

| Trial | Baseline p50 / p95 (ms) | Candidate p50 / p95 (ms) |
|---|---:|---:|
| 1 | 8 / 8 | 7 / 8 |
| 2 | 10 / 11 | 8 / 25 |
| 3 | 7 / 9 | 8 / 12 |

Latency covers the MCP round trip. Each percentile uses only four questions,
and unrelated compilation ran on the same host, so these timings are descriptive
and do not establish a performance difference. A separate offline grep run on
the same fixture found the same retrieval scores. Its zero latency/context
fields are evaluator placeholders and are not server measurements.

Reproduce with the `coding-v1 --candidate --concurrency 1` command above, three
times. The ignored `coding_corpus_replays_offline_with_identical_ab_results`
smoke test also asserts full evidence recall@10 and identical A/B scores/context;
it needs a server binary at `target/release/ai-memory`.

### The triple: accuracy + latency + context-tokens

Every run — single-config or A/B — reports three things per slice, not
just accuracy:

- **accuracy** — `hit@k` / `recall@k` / `recall-all@k`;
- **latency** — `memory_query` MCP round-trip **p50 / p95** in ms;
- **context tokens** — the context an agent would ingest from the result,
  estimated as **chars / 4** over each returned hit's `title` + `snippet`
  (a documented heuristic, not a real tokenizer), reported **mean / median**.
  The **top 5 context tokens** mean counts only the first five displayed hits
  per question, or all hits if fewer were returned. It is unavailable for `grep`,
  which returns session ranks without display text. The count is measured from
  those hits. The top-five figures published for 3.0.0 were instead prorated
  from the all-hits total by `min(returned, 5) / returned`, so do not compare
  the two directly.

### `retrieval --engine raw-rag` — source-preserving local baseline

This opt-in engine adapts the fixed Raw-RAG pipeline from
[arXiv:2610.30755v1, Appendix B](https://arxiv.org/html/2610.30755v1#A2):
index overlapping source windows, retrieve dense candidates, rerank them,
and optionally display complete source turns. It runs inside the evaluator
without an `ai-memory` server, store writes or production configuration changes.

The defaults are 256-token windows with 32-token overlap, dense top-128 and
cross-encoder top-15. Models are **all-MiniLM-L6-v2** for embeddings and
**cross-encoder/ms-marco-MiniLM-L6-v2** for reranking, both on the CPU. Every
model file is SHA-256 pinned. The cross-encoder revision is
`233902d25c440f23af6f7d6e94d2946bac0bee0a`; an on-demand test checks its logits
against the example in its model card.

These are local-model experiments, **not reproductions of the paper's scores**:
windows use MiniLM's WordPiece tokenizer, not the paper's GPT-4 tokenizer;
models differ; windows reset at each supplied session boundary so every
window has one session attribution. Each source turn includes its session
date and role. Original body bytes are preserved by tokenizer offsets rather
than decoded back from token ids. Retrieval never reads gold answers,
`answer_session_ids`, or `has_answer` flags.

Download models explicitly once (about 175 MiB combined), then run offline:

```bash
cargo build --release -p ai-memory-eval -p ai-memory-cli
target/release/ai-memory-eval retrieval --engine raw-rag \
  --dataset-variant coding-v1 --raw-rag-fetch-models --ks 1,3,5,10,15

# No download; also independent of --server-bin:
target/release/ai-memory-eval retrieval --engine raw-rag \
  --dataset-variant coding-v1 --ks 1,3,5,10,15
```

Model files live under `evals/models/` by default (`--raw-rag-models` changes
the root). Missing or changed files fail with fetch instructions. There is
no automatic download or fallback to lexical scoring. Oversized dense
inputs or cross-encoder pairs fail instead of silently truncating them;
reduce the window size for long queries.

The protocol knobs are `--raw-rag-chunk-tokens`, `--raw-rag-overlap-tokens`,
`--raw-rag-candidates`, `--raw-rag-top-k` and
`--raw-rag-no-turn-expansion`. Whole-turn display is on by default. It changes
reader-visible context only: the cross-encoder always scores the selected
window. Repeated turns in different selected windows are retained, in
relevance order, as in the reference condition. There is no extra evidence
token cap. `--ks` must fit within the selected-window budget.

Raw-RAG processes questions sequentially with a fresh in-memory index for
each question's supplied haystack, with no additional temporal filtering or
chronological reordering of selected evidence. It does not use the server's embedding
cache. Candidate/server/ingest/reachability knobs are rejected on this
engine; use separate runs with the same dataset, question selection, cutoffs
and build to compare with the existing modes:

```bash
for mode in hooks whole-session captured-session; do
  target/release/ai-memory-eval retrieval --dataset-variant coding-v1 \
    --ingest "$mode" --embeddings local --concurrency 1 --ks 1,3,5,10,15
done

target/release/ai-memory-eval retrieval-compare \
  --baseline evals/runs/<hooks-run> --candidate evals/runs/<raw-rag-run>
```

JSON and Markdown reports reuse the existing session-level hit/recall/
recall-all scoring, query latency and chars/4 context estimate. Multiple
windows from one session count once for retrieval metrics, but all displayed
evidence contributes to context cost. Raw-RAG JSON adds a `raw_rag` object
with protocol settings, file hashes, indexing/dense/reranking timings and
each selected window's session UUID, token/byte offsets and logit. Existing
server/grep reports do not gain this field. Query latency excludes indexing,
model loading and downloads; indexing times are reported separately.

`--qa` reuses the existing answerer/judge configuration over the actual
selected evidence; credentials are optional, and missing QA configuration
produces the existing reported skip. Retrieval metrics alone do not measure
answer accuracy, causal-path coverage or how an agent uses follow-up reads.
Raw-RAG's expanded raw turns and production snippets have different context
budgets and capture policies, so report their context costs and do not treat
session hit@k as a like-for-like answer-quality comparison.

Ordinary tests use no models or network. After the explicit download, run the
two additional checks deliberately:

```bash
cargo test -p ai-memory-eval cross_encoder_matches_the_model_cards_reference_logits -- --ignored
cargo test -p ai-memory-eval raw_rag_scores_a_fixture_without_a_server_and_records_its_protocol -- --ignored
```

### `retrieval` A/B mode (R2)

Pass a **candidate** config and the same question set runs through two
fresh servers (baseline + candidate) and gains a baseline→candidate delta
table (markdown + JSON). A/B mode turns on with `--candidate` or any
`--candidate-*` knob; without one, the single-config path is unchanged.

Baseline knobs: `--embeddings none|local` (also = vectors off/on),
`--reranker` (sets `AI_MEMORY_RERANKER=llm`; needs a provider via
`--server-env`), `--local-reranker` (sets `AI_MEMORY_RERANKER=local`, seeding
the pinned `hindsight-ai/hs-rerank-1` cross-encoder from `evals/models/`),
`--server-env KEY=VALUE` (any server env, repeatable),
`--query-arg KEY=JSON` (extra `memory_query` args, repeatable — so future
knobs like `pin_first` / `include_superseded` can be A/B'd;
`query`/`workspace`/`project`/`limit` are reserved). Each has a
`--candidate-*` twin (`--candidate-embeddings`, `--candidate-reranker`,
`--candidate-local-reranker`, `--candidate-server-env`,
`--candidate-query-arg`). Without
`--candidate-embeddings`, the candidate inherits the baseline `--embeddings` flag.
Set the reranker, server environment, and query arguments independently for
each side.

On each side the last `AI_MEMORY_EMBEDDING_PROVIDER` override takes priority
over the flag. Only `local` seeds local embedding models and enables the
document cache by default. Use `none` to turn vectors off. An empty provider is rejected
because it would let the server start a model download. The report records
the effective mode as `zero-llm`, `local-embeddings` or `external-embeddings`
for a provider such as OpenAI.

For a server with embeddings, the last `AI_MEMORY_EVAL_EMBEDDING_CACHE_DIR`
override on each side selects the document cache directory. An empty value
disables the cache for that side. `--no-embedding-cache` disables it for
both sides even if an override names a directory.

The last `AI_MEMORY_RERANKER` override also takes priority on each side.
Only `local` and its alias `hs-rerank-1` need the local cross-encoder.
For example, `--local-reranker --server-env AI_MEMORY_RERANKER=` skips
the reranker download and reports `reranker=off`.

The report's config line names every `--server-env` variable and
prints `<redacted>` for the value of any variable
with a `KEY`, `APIKEY`, `TOKEN`, `SECRET`, `PASSWORD`, `PASSWD`,
`CREDENTIALS` or `HEADERS` word
(`OPENAI_API_KEY`, `AI_MEMORY_LLM_HEADERS`), so a provider key passed for
`--reranker` never reaches a published report. The values it keeps, and
every `--query-arg` value, also pass through the built-in sanitizer patterns
that hook capture applies, so a password inside a URL shows as
`[REDACTED:<kind>]`.

The spawned servers do not inherit `AI_MEMORY_*` settings from the evaluator's
environment. Pass intended server settings through `--server-env` or
`--candidate-server-env` so the report records them. System settings such as
`PATH`, home directories and certificate configuration remain inherited.

To investigate local-embedding run variance, pass `--query-arg explain=true`
for the baseline and `--candidate-query-arg explain=true` for the candidate
in an A/B run. When the server returns `streams_active`, each question's JSON
record contains `vector_stream_active` and the Markdown report counts active,
inactive, and unreported queries. The vector stream can be active with zero
hits. Capacity limits, provider errors, and FTS-only query modes can all leave
it inactive. Missing diagnostics from an older server are unreported. Keep the
explain setting the same when comparing latency because the explanation adds
work to the query.

An active vector stream tells you the query had a vector. A session page
can still lack one if its embedding failed. To check document coverage
for [#1854](https://github.com/akitaonrails/ai-memory/issues/1854), add
`--keep-data-dir` to the retrieval run. After it finishes, set `data_dir`
to the path logged at `eval server up` for the side you want to inspect.
Each `lme-<question_id>` project has its own haystack.

```bash
sqlite3 -readonly -header "$data_dir/db/memory.sqlite" <<'SQL'
SELECT pr.name AS project, COUNT(*) AS current_sessions,
       COUNT(e.page_id) AS with_vector,
       COUNT(CASE WHEN e.page_id IS NULL THEN f.page_id END) AS unresolved
FROM pages AS p
JOIN projects AS pr ON pr.id = p.project_id
LEFT JOIN page_embeddings AS e ON e.page_id = p.id
LEFT JOIN page_embed_failures AS f ON f.page_id = p.id
WHERE p.is_latest = 1 AND p.path GLOB 'sessions/*.md'
GROUP BY pr.id ORDER BY pr.name;
SQL
```

The failure log includes skipped and unreadable pages and keeps entries
after a successful retry. `unresolved` counts only logged pages that still
lack a vector. These counts describe the final store. They cannot tell you
which pages ranked for a query. The retained directory contains the replayed
sessions. Remove it after inspection.

```bash
# Run the same configuration twice to measure run-to-run variation:
cargo run --release -p ai-memory-eval -- retrieval --candidate --sample 2

# Vectors off vs on, full run:
cargo run --release -p ai-memory-eval -- retrieval --fetch \
    --candidate-embeddings local

# A future memory_query knob, baseline off vs candidate on:
cargo run --release -p ai-memory-eval -- retrieval --fetch \
    --candidate-query-arg include_expired=true
```

Output: `evals/runs/<timestamp>-retrieval/report.{json,md}` — the JSON is
`{ baseline, candidate, delta }`; the markdown carries both per-slice
triples and an `overall` delta table. Publish full-dataset A/B numbers in
`docs/benchmarks/retrieval-ab-r2.md`.

### `retrieval-compare` — two saved runs, question by question

An A/B run compares two configs of one build in one process. A release
comparison pairs runs of two builds made on different days, and its slice
averages say how much moved, not which questions moved or how.
`retrieval-compare` reads the `report.json` of two single-config runs (the
run directory or the file), pairs questions by id, and prints:

- hit@k and recall@k over the questions both runs scored, plus strict
  recall-all@k (`base recall-all`, `cand recall-all`, `Δ recall-all`,
  `all +/−`) when both saved reports include `recall_all_at`, with the
  questions gained and lost at each k;
- every question whose first hit moved: the cutoffs it crossed, its recall
  at the largest k and its latency on each side, widest moves and losses
  first;
- multi-session completion flips (`recall-all@5`, or at the largest k when 5 is
  not measured) for paired questions whose `recall_all_at` flipped between
  `0.0` and `1.0` even when their first hit did not move;
- per question type, how many moved earlier and how many later.

Each report must use each question ID only once. If an ID repeats within
the baseline, candidate or optional FTS report, the comparison identifies
the report and ID and stops before pairing questions.

Runs that share questions must use the same `--ks` cutoffs. When both reports
record a dataset SHA-256, the digests must also match. The original and cleaned
LongMemEval-S reuse question IDs but have different session histories. If an
optional `--fts` report covers any paired question, it must match the
candidate's grid, and every recorded digest among the three reports must
agree. Every question in a report must carry the same complete hit/recall
cutoff grid. The comparison rejects mismatches before printing a table.
Configs and question sets may differ, and older reports that lack later
optional fields, including the digest, still load. Empty runs and runs with
no shared questions remain supported. If no question IDs overlap, the
comparison shows the run labels and question counts and omits scores and
ranking changes. A zero score means a measured miss on shared questions.
The comparison labels show each report's recorded concurrency when available.
A/B reports and `retrieval-compare` also show `embedding_cache=true` on each
side that recorded the document embedding cache as enabled. This setting
does not count cache hits. Older reports can omit the field, so a missing
label alone cannot establish that a run was cold.
Keep both the question set and concurrency fixed when comparing revisions.
Each worker queries its project as soon as it finishes ingesting that
question. Other workers can still be adding rows to the same FTS5 tables.
Project filters restrict which rows can match, but
[BM25](https://www.sqlite.org/fts5.html#the_bm25_function) uses statistics
from the whole table. Even with embeddings off, a hit near a cutoff can
move as the corpus grows.

For a small control from [#1854](https://github.com/akitaonrails/ai-memory/issues/1854),
run these two LongMemEval-S questions with the same build and compare the
two reports. Check hit@10 for `57f827a0` and `vector_stream_active` for both.
The exact ranks depend on when each query runs.

```bash
for n in 1 2; do
    cargo run --release -p ai-memory-eval -- retrieval --fetch \
        --question-id 57f827a0,71017276 --concurrency "$n" \
        --embeddings none --query-arg explain=true \
        --server-env AI_MEMORY_RETRIEVAL__OBSERVATION_STREAM=true \
        --server-env AI_MEMORY_EVAL_SKIP_WIKI_CHECKPOINTS=1
done
```

`--concurrency 1` serializes the workers, but earlier questions still
contribute to the index. To isolate one question, repeat the command with
only `--question-id 57f827a0` in a fresh run on each side.

```bash
cargo run --release -p ai-memory-eval -- retrieval-compare \
    --baseline evals/runs/<previous release local run> \
    --candidate evals/runs/<release candidate local run> \
    --fts evals/runs/<release candidate FTS run>
```

Moves of one cutoff in both directions, spread across types, are what
questions near a cutoff trading places look like. Moves that skip cutoffs,
all go one way, or cluster in one type point at a ranking change (#1854).
`--fts` takes the candidate build's FTS run. The comparison marks a moved
question `yes` if its row matches the FTS row's hit, recall,
retrieved-session, and context-token values, or `no` if those values differ.
A question missing from the FTS run is marked `unavailable`. A match near
the 250 ms query embedding wait can suggest fallback. To confirm whether
the vector stream ran, check `vector_stream_active` in retrieval reports
generated with `--query-arg explain=true`. Compare single-config reports
when starting from an A/B run.

Strict `recall-all@k` scores each question as 1 only when every evidence
session appears in the top k distinct retrieved sessions, otherwise 0.
Slice scores average those per-question values. Finding one of two required
sessions gives `hit@k = 1`, `recall@k = 0.5`, and `recall-all@k = 0`.
JSON reports use `recall_all_at` for per-question, slice and A/B delta values.

### `retrieval` QA-accuracy mode (R2b, opt-in, live LLM)

R2a scores *retrieval*. `--qa` adds an opt-in **end-to-end answer-quality**
metric so the `answer`/`reasoning` MCP features can be proven later. It is
**OFF by default and makes REAL LLM API calls**, gated behind a key. Per
scored question, with QA on, the harness:

1. gets a candidate answer — the server's own `answer` field when a future
   `answer=true` feature populates it, otherwise a **synthesis** LLM call
   over the retrieved snippets (the exact context an agent would receive);
2. **grades** that candidate against the dataset's gold answer with an
   LLM-as-judge (`{correct, reason}`), LongMemEval-style;
3. reports **QA accuracy** (fraction correct) per slice — plus the
   answer-step latency (p50/p95) and answer-token estimate — alongside the
   R2a triple, in both the single-config and A/B reports. Provider+model
   names are recorded; **keys never are**.

If an answer or grading call fails, that question still counts toward
retrieval metrics. Each side reports accuracy over its graded answers.
An A/B report includes `delta.qa_accuracy` only when both sides graded
the same nonempty set of question IDs. If the two accuracy figures cover
different questions, the Markdown report explains why it omits the delta.

Flags: `--qa`, `--qa-provider <name>`, `--qa-model <model>` (required to
enable), `--qa-base-url`, `--qa-api-key`/`--qa-api-key-env` (defaults to the
provider's canonical env var, e.g. `GEMINI_API_KEY`), `--qa-token-file`
(oauth/codex/copilot). The grader defaults to the answerer and is overridable
per field: `--qa-grader-provider`/`-model`/`-base-url`/`-api-key`/
`-api-key-env`/`-token-file`.

**Gating:** if `--qa` is set but the provider/key cannot be resolved, the run
prints a SKIP line and continues with QA off (retrieval metrics unaffected),
exiting success — so a keyless CI stays green. The default non-QA path stays
zero-LLM.

```bash
# Keep keys in the process env only for the run; never echo a key.
set -a; source ~/.config/zsh/secrets; set +a   # or export GEMINI_API_KEY=...
cargo run -p ai-memory-eval -- retrieval --sample 3 \
    --qa --qa-provider gemini --qa-model gemini-2.5-flash
```

### `retrieval` decomposition instruments

These flags split a hit@k number into evidence the index never saw and
ranking on evidence it did. All are opt-in; the defaults reproduce the
published baselines. The results are in
[`docs/benchmarks/longmemeval-s-decomposition-2026-10-12.md`](../docs/benchmarks/longmemeval-s-decomposition-2026-10-12.md).
On a 3.0 server the observation stream is on by default, so reproducing a
2.6-era baseline also needs
`--server-env AI_MEMORY_RETRIEVAL__OBSERVATION_STREAM=false`.

- `--reachability` reads every evidence session back after the query and
  reports, per slice, how many answer-bearing turns (the dataset's
  `has_answer` flag) survive into the session page, the observation bodies,
  and the first 512 tokens the local embedder reads. A turn counts as
  reachable when at least half of its distinctive tokens (content words that
  occur in at most 3 sessions of the haystack) are on that surface. The
  module docs in `src/retrieval/reachability.rs` give the exact definition.
  It needs the local model's tokenizer, which it fetches into
  `evals/models/` if missing.
- `--engine grep` ranks each question's raw sessions by query-term overlap
  in-process, with no server. It follows agentmemory's grep adapter exactly
  and matches its archived per-question results.
- `--ingest whole-session` writes each raw session as one page through
  `POST /admin/write-page` and then queries as usual: ranking on full
  evidence. `--ingest captured-session` writes one page per session holding
  only the text capture keeps (user turns up to 16 KiB, assistant excerpts up
  to 2 KB).
- `--date-prefix turn|session-start|none` moves the session date off every
  turn (`turn` is the default).
- `--stratify N` scores the first N questions of each type, so a cheap run
  covers every slice (`--sample` takes a prefix, which is all one type).
- `--dataset-variant s-cleaned` runs on the cleaned LongMemEval-S
  re-release (pinned by sha256) that other systems report on.

`--candidate-ingest` and `--candidate-date-prefix` put either knob into an
A/B run. The A/B delta table also counts per-question flips (`+gained/-lost`),
which shows whether a net delta is many changes cancelling out or a few in
one direction.

```bash
cargo run --release -p ai-memory-eval -- retrieval --engine grep
cargo run --release -p ai-memory-eval -- retrieval --reachability \
    --ingest hooks --candidate-ingest whole-session
cargo run --release -p ai-memory-eval -- retrieval --stratify 5 \
    --date-prefix turn --candidate-date-prefix session-start
```

Honest-numbers notes:

- capture is production-shaped: excerpts are bounded at the 2 KB
  privacy boundary. The decomposition measured what that costs: pages
  holding exactly the captured text score 0.968 FTS `hit@5` against
  0.972 for whole raw sessions. The larger cost was the zero-LLM session
  page, which indexed only 80-character turn titles; the observation
  stream (on by default in 3.0) puts the observation bodies back into
  ranking;
- each session's original date is prepended to its turn text, since a
  replayed history must carry its own timestamps (the official
  harness exposes the same information to retrievers). The prefix is 39
  characters, about half of a turn title, and production capture adds
  none, so the default `--date-prefix turn` understates the pipeline on
  this content (+0.133 FTS `hit@5` on a 120-question sample with the date
  moved to session start). It stays the default so earlier baselines
  remain reproducible;
- other systems' published numbers on this dataset (e.g. agentmemory's
  95.2% `recall_any@5`, mcp-memory-service 0.804 R@5) use the same
  statistic as our `hit@5`. agentmemory's indexes whole raw sessions
  directly, a component measurement rather than a pipeline one, so it is
  not like-for-like with the default `--ingest hooks` numbers. Its
  0.967 is a different benchmark (the grep baseline on its 15-query
  coding-agent-life-v1 corpus), not LongMemEval-S.
