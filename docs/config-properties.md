# Configuration properties

Every key ai-memory accepts in `config.toml`, one table per section. Each row gives the default as shipped in code, the environment variable that sets the same key, and a one-line purpose. For commented examples and longer explanations, read `crates/ai-memory-cli/templates/config.default.toml`, which `ai-memory init` writes into a new data directory. Per-repository `.ai-memory.toml` marker keys (such as `[workstream] attach_direct_launches`, `[briefing]`, and `[capture] ignore_paths`) live in the repository rather than `config.toml` and are documented in [`marker-file.md`](marker-file.md).

Environment variables use the prefix `AI_MEMORY_`. A top-level key `bind` is `AI_MEMORY_BIND`, and a key inside a section uses a double underscore, so `decay.lambda` is `AI_MEMORY_DECAY__LAMBDA`. A list is set from the environment as an array, for example `["a","b"]`. The keys `allowed_hosts`, `cors_allow_origins`, `ingest.drop_events`, `auth.trusted_proxy_cidrs` and `auth.oauth.client_origins` also accept a comma separated string. Where a key reads a different variable, the Env column names it. A dash in the Env column means the key has no environment form. Order of precedence: built-in defaults, then `config.toml`, then the environment, then command-line flags.

Defaults that come from a named constant or from another crate say so in the Default cell. Settings that exist only as environment variables are not keys, so they are not listed.

## Top-level keys

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `data_dir` | Platform local data directory + `ai-memory` (`dirs::data_local_dir()`) | `AI_MEMORY_DATA_DIR` | Root directory holding `wiki/`, `raw/`, `db/`, `models/` and `logs/`. The config file lives inside it, so `config.default.toml` omits the key by design; `--data-dir` sets it too. |
| `language` | `"en"` | `AI_MEMORY_LANGUAGE` | Human-facing CLI language (`en`, `pt-BR`, `es-AR`, `zh-CN` or `tr`); overridden by `--language`. Browser language is per request. |
| `bind` | `127.0.0.1:49374` (`DEFAULT_BIND`) | `AI_MEMORY_BIND` | HTTP bind address used by `ai-memory serve`. |
| `tcp_keepalive_secs` | `60` (`DEFAULT_TCP_KEEPALIVE_SECS`) | `AI_MEMORY_TCP_KEEPALIVE_SECS` | Idle seconds before TCP keepalive probes start on an accepted connection. 0 disables keepalive. |
| `server_url` | Derived from `bind`; `http://127.0.0.1:49374` for the default bind (`DEFAULT_SERVER_URL`) | `AI_MEMORY_SERVER_URL` | Base URL thin-client commands use to reach the server. |
| `release_base_url` | unset (the GitHub Releases page of `akitaonrails/ai-memory`) | `AI_MEMORY_RELEASE_BASE_URL` | Releases URL `ai-memory upgrade` resolves the latest tag from and downloads from, for forks, mirrors and hermetic tests. |
| `base_path` | empty | `AI_MEMORY_BASE_PATH` | URL subpath the server is mounted under, prepended by thin-client commands to `/admin/*` requests. |
| `log_level` | `info` | `AI_MEMORY_LOG_LEVEL` | Default tracing filter. `RUST_LOG` overrides it. |
| `allowed_hosts` | `["localhost", "127.0.0.1", "::1"]` | `AI_MEMORY_ALLOWED_HOSTS` | Host header allowlist for the HTTP server (DNS-rebinding defence). |
| `cors_allow_origins` | `[]` | `AI_MEMORY_CORS_ALLOW_ORIGINS` | Origins allowed to make cross-origin requests to `/api/v1`. Empty means same-origin only. |
| `hook_rate_per_sec` | `0.0` | `AI_MEMORY_HOOK_RATE_PER_SEC` | Hook ingest tokens per second per actor and session source. 0 disables the limiter. |
| `hook_rate_burst` | `0.0` (falls back to the rate, minimum one token, when the limiter is on) | `AI_MEMORY_HOOK_RATE_BURST` | Burst size of the hook ingest limiter. |
| `capture_assistant` | `false` | `AI_MEMORY_CAPTURE_ASSISTANT` | Server side half of the assistant turn capture opt-in on native `Stop` events (Claude Code, Codex, OpenCode 2, Antigravity CLI, Junie, Pi, and OMP). |
| `assistant_excerpt_max_bytes` | `2000` | `AI_MEMORY_ASSISTANT_EXCERPT_MAX_BYTES` | Byte cap on the stored assistant excerpt when `capture_assistant` is on. Clamped to 16 KiB. |
| `consolidate_on_session_end` | `false` | `AI_MEMORY_CONSOLIDATE_ON_SESSION_END` | Queue LLM consolidation on SessionEnd when an LLM provider is configured. |
| `backfill_on_start` | `true` | `AI_MEMORY_BACKFILL_ON_START` | Import a project's existing local harness history once, when SessionStart finds its store empty. |
| `run_autowire` | `true` | `AI_MEMORY_RUN_AUTOWIRE` | Install a harness's hooks and MCP server on the first `ai-memory run` launch when they are missing. |
| `claude_true_yolo` | `false` | `AI_MEMORY_CLAUDE_TRUE_YOLO` | Deprecated and ignored since 3.4.3: `ai-memory run --yolo` on Claude always forces `bypassPermissions` now. Still loads; `ai-memory run` asks you to remove it. |
| `pi_tool_exposure` | `"direct"` | `AI_MEMORY_PI_TOOL_EXPOSURE` | How the generated Pi extension registers ai-memory's MCP tools: `direct` (declared to the model) or `codemode` (reached through Pi's codemode tool). |
| `pi_direct_tools` | unset | `AI_MEMORY_PI_DIRECT_TOOLS` | Optional list of ai-memory MCP tool names kept `direct` in the generated Pi extension while deferring all other tools (`exposure: "deferred"`) and activating Pi's `tool_search` on `session_start`. `[]` defers all tools. Mutually exclusive with `pi_tool_exposure = "codemode"`. |
| `pi_tool_overrides` | unset | `AI_MEMORY_PI_TOOL_OVERRIDES` | Optional relative path inside the config directory to a JSON file (max 64 KiB) that shortens declared `description` and/or filters declared `params` for chosen ai-memory tools in the generated Pi extension. Validated offline against the compiled MCP tool catalog. Orthogonal to `pi_tool_exposure` and `pi_direct_tools`. |
| `strip_root_combinators` | `false` | `AI_MEMORY_STRIP_ROOT_COMBINATORS` | Strip root level `anyOf`, `oneOf` and `allOf` from MCP tool input schemas on every `tools/list`. |
| `gemini_safe_schemas` | `false` | `AI_MEMORY_GEMINI_SAFE_SCHEMAS` | Serve MCP tool schemas in the subset Vertex and Gemini accept. Implies `strip_root_combinators`. |
| `reranker` | unset | `AI_MEMORY_RERANKER` | Post-fusion reranker for `memory_query`: `local` (alias `hs-rerank-1`) runs the SHA-256-pinned `hindsight-ai/hs-rerank-1` cross-encoder in process on CPU (~250 MB fetched once into `<data_dir>/models/hs-rerank-1/`, calibrated `[0, 1]` scores, no API key or egress); `llm` needs a generative provider; `decisions-choice` needs `OPENAI_API_KEY` and explicit `llm_model`, without a generative provider (choice probabilities are relative, so leave `min_relevance` unset), or calls the gateway a [`[rerank_endpoint]`](#rerank_endpoint) table names; `gemini-decisions` calls Google's Gemini Decisions API (`POST /v1beta/decisions`, `gemini-decision-1` or `gemini_decisions_model`) with `GEMINI_API_KEY` or `GOOGLE_API_KEY` in `x-goog-api-key` (or a [`[rerank_endpoint]`](#rerank_endpoint) gateway) without a generative provider, returning calibrated `[0, 1]` scores compatible with `min_relevance`; `rerank-api` posts a Cohere-style `/rerank` request to the `[rerank_endpoint]` URL and needs normalized `[0, 1]` scores. Case-insensitive; other values refuse startup. |
| `rerank_llm_format` | `"indexed"` | `AI_MEMORY_RERANK_LLM_FORMAT` | Reply shape `reranker = "llm"` asks for: `indexed` (one `{candidate, relevance}` object per candidate) or `array` (one number per candidate in prompt order, fewer generated tokens; a reply with the wrong count or an out-of-range value keeps the pre-rerank order). Other values refuse startup; other rerankers ignore it. |
| `gemini_decisions_model` | unset (`gemini-decision-1`) | `AI_MEMORY_GEMINI_DECISIONS_MODEL` | Model the direct `reranker = "gemini-decisions"` sends to Google, such as `gemini-decision-2` ([Google's model page](https://aistudio.google.com/docs/models/gemini-decision-2)). Google reports probabilities and score confidence differently per model and asks to re-tune thresholds when switching, so re-tune `min_relevance` after switching ([migration notes](https://aistudio.google.com/docs/decisions-api#calibration-migration)). Trimmed; a blank value, more than 128 bytes, or any character other than ASCII letters, digits, `.`, `-` and `_` refuses startup. With a [`[rerank_endpoint]`](#rerank_endpoint) table, `rerank_endpoint.model` is sent instead; that case and every other reranker ignore it with a startup warning. |
| `rerank_timeout_secs` | `20` (`ai_memory_llm::reranker::RERANK_TIMEOUT`) | `AI_MEMORY_RERANK_TIMEOUT_SECS` | Seconds one rerank call may take before `memory_query` keeps the pre-rerank order. Must be at least 1. |
| `rerank_overfetch` | `3` (`ai_memory_llm::reranker::RERANK_OVERFETCH`) | `AI_MEMORY_RERANK_OVERFETCH` | Candidates fetched and scored per requested hit, `1` to `3`, with at most 30 scored. Lower values shorten the rerank call but narrow the pool a relevant page can be promoted from. The number of returned hits does not change. Other values refuse startup. |
| `rerank_candidate_chars` | unset | `AI_MEMORY_RERANK_CANDIDATE_CHARS` | Characters of each candidate's page body (`1` to `8000`) that `reranker = "llm"` or `"rerank-api"` judges instead of the 600-byte FTS snippet. The budget covers the whole candidate text, snippet included when `rerank_candidate_window` is on. Larger values make each rerank call bigger and slower (up to 30 candidates per call). Client-visible `hit.snippet` values stay unchanged; other rerankers ignore it with a startup warning. Other values refuse startup. |
| `rerank_candidate_window` | `false` | `AI_MEMORY_RERANK_CANDIDATE_WINDOW` | When `true` alongside `rerank_candidate_chars`, the candidate text starts with the FTS snippet, then a blank line, then the page body. Setting `true` without `rerank_candidate_chars` refuses startup. |
| `gemini_decisions_api_key_envs` | `[]` | - | Names of environment variables with extra Gemini API keys for `reranker = "gemini-decisions"`, after `GEMINI_API_KEY`/`GOOGLE_API_KEY` (or after `rerank_endpoint.api_key_env` on a gateway, which must then be set). Searches take turns across the keys, and one that cannot answer hands the search to the next: a `429`, exhausted quota, a refused key or project (`401`, `403`, or a `400` naming an invalid key or `FAILED_PRECONDITION`) or a `5xx` moves the same search to the next key within `rerank_timeout_secs` and sets the key aside for the retry hint (at least 30 s) or `llm_quota_cooldown_secs`; when every key is set aside, the search keeps the fused order without a request. A listed variable that is missing or empty refuses startup; other rerankers ignore the list with a startup warning. See [gemini-decisions](llm-providers.md#security-and-gotchas). |
| `llm_provider` | unset | `AI_MEMORY_LLM_PROVIDER` | LLM provider: `anthropic`, `openai`, `gemini`, `openai-compat`, `openai-oauth`, `anthropic-oauth`, `codex`, `copilot`, `opencode`, `cursor`, `vertex` or `bedrock`. |
| `llm_model` | unset | `AI_MEMORY_LLM_MODEL` | Model override for the LLM provider; required explicitly by `decisions-choice` unless `[rerank_endpoint]` names a gateway. |
| `llm_base_url` | unset | `AI_MEMORY_LLM_BASE_URL` | Endpoint override for the LLM provider. Required for `openai-compat`; `decisions-choice` accepts only the canonical OpenAI origin or credential-free HTTP loopback IP origins; a gateway goes in `[rerank_endpoint]` instead. |
| `llm_compat_strict` | `true` | `AI_MEMORY_LLM_COMPAT_STRICT` | Send `response_format=json_schema` (strict) to the `openai-compat` provider. |
| `llm_compat_disable_thinking` | `false` | `AI_MEMORY_LLM_COMPAT_DISABLE_THINKING` | Send `chat_template_kwargs: {"enable_thinking": false}` on every `openai-compat` chat request. |
| `llm_compat_stream` | unset | `AI_MEMORY_LLM_COMPAT_STREAM` | Set `false` to request non-streaming JSON from `openai-compat`; `true` is rejected because SSE is unsupported. |
| `llm_timeout_secs` | `300` (`ai_memory_llm::DEFAULT_REQUEST_TIMEOUT_SECS`) | `AI_MEMORY_LLM_TIMEOUT_SECS` | Per-request timeout for chat completions and the Copilot token exchange. The openai-oauth token refresh keeps its own ceiling. |
| `llm_request_metadata_headers` | `false` | `AI_MEMORY_LLM_REQUEST_METADATA_HEADERS` | Add `x-ai-memory-workload` (`consolidation`, `profile`, `dream`, `lint`, ...) to every `openai-compat` chat attempt, plus `x-ai-memory-workspace`, `x-ai-memory-project` and `x-ai-memory-user` when the operation reads one scope or acts for one user. Values are names, never page content. Other providers never send them. |
| `bootstrap_max_concurrent` | `1` | `AI_MEMORY_BOOTSTRAP_MAX_CONCURRENT` | How many live `bootstrap` runs may call the LLM at once across projects. Runs for the same project always wait for each other. Must be at least 1. |
| `llm_max_concurrent` | `4` (`ai_memory_llm::DEFAULT_LLM_MAX_CONCURRENT`) | `AI_MEMORY_LLM_MAX_CONCURRENT` | Server-wide cap on concurrent LLM calls across all workloads (`0` disables gating). When `>= 2`, one slot stays reserved for foreground interactive calls (`query_answer`, `rerank`) and queued foreground calls wake before background calls. |
| `llm_max_background_per_project` | `2` (`ai_memory_llm::DEFAULT_LLM_MAX_BACKGROUND_PER_PROJECT`) | `AI_MEMORY_LLM_MAX_BACKGROUND_PER_PROJECT` | Maximum concurrent background LLM calls for one `(workspace, project)` scope (`consolidation`, `auto_improve`, `bootstrap`, `lint`, `profile`, `dream`, `experience`). Must be at least 1 when `llm_max_concurrent > 0`. |
| `llm_reasoning_effort` | unset (the model default applies; Gemini/Vertex keep `thinkingBudget: 0` on 2.5/3.5/3.8 Flash non-lite) | `AI_MEMORY_LLM_REASONING_EFFORT` | Reasoning effort: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `ultra` or `persistent`. Mapped per provider (including Gemini / Vertex `thinkingLevel` on Gemini 3/4 and `thinkingBudget` on Gemini 2.5). Bedrock, Copilot and Cursor do not send it. An `[llm.<task>]` profile or a fallback entry can replace it with its own `reasoning_effort`. |
| `llm_temperature` | unset (each workload keeps its own value: 0.2 for consolidation/bootstrap, 0.1 for auto-improvement) | `AI_MEMORY_LLM_TEMPERATURE` | Sampling temperature pinned on every LLM chat request, between `0.0` and `2.0`. For providers that accept only their default temperature (usually `1.0`). Models a provider already sends no temperature to stay that way. |
| `llm_api_key_file` | unset | `AI_MEMORY_LLM_API_KEY_FILE` | `openai-compat` only: read the API key from this file instead of `LLM_API_KEY`, on first use and once more after a `401`, so a rotated token reaches a running server. Relative paths resolve against the data dir. Wins over an ambient `LLM_API_KEY`. |
| `llm_headers` | `[]` | `AI_MEMORY_LLM_HEADERS` | Extra HTTP headers on every LLM chat request, as `Name: Value` or `Name=Value` entries. |
| `llm_quota_cooldown_secs` | `900` (`ai_memory_llm::DEFAULT_QUOTA_COOLDOWN`) | `AI_MEMORY_LLM_QUOTA_COOLDOWN_SECS` | How long a fallback chain (`[[llm_fallbacks]]` or a task's `[[llm.<task>.fallbacks]]`) skips a candidate that reported exhausted credit, quota or billing before the next call tries it again. Accepted range 30 to 86400. |
| `embedding_provider` | unset (in-process local embeddings) | `AI_MEMORY_EMBEDDING_PROVIDER` | Embedding provider: `local`, `none`, `openai`, `voyage`, `google` or `gemini`, `openai-compat`, or `copilot`. |
| `embedding_model` | unset | `AI_MEMORY_EMBEDDING_MODEL` | Provider-specific embedding model override. For `local`, accepts `all-MiniLM-L6-v2` (default), `intfloat/multilingual-e5-small` (alias `multilingual-e5-small`), or `BAAI/bge-small-en-v1.5` (alias `bge-small-en-v1.5`). With no `embedding_provider` set, any other name is ignored with a startup warning and the default local model runs. For `google`/`gemini`, configuring `gemini-embedding-2` relabels vectors stored under the retired `gemini-embedding-2-preview` at startup (same embedding space per Google), with no re-embed. |
| `embedding_dim` | unset | `AI_MEMORY_EMBEDDING_DIM` | Embedding dimension override. It must match the model. |
| `embedding_base_url` | unset | `AI_MEMORY_EMBEDDING_BASE_URL` | Embedding endpoint override. Required when `embedding_provider` is `openai-compat`. |
| `embedding_query_prefix` | unset | `AI_MEMORY_EMBEDDING_QUERY_PREFIX` | Text prepended to every embedding query for the `openai` and `openai-compat` embedders. Kept verbatim. |
| `embedding_document_prefix` | unset | `AI_MEMORY_EMBEDDING_DOCUMENT_PREFIX` | Text prepended to every page before embedding. Part of the stored embedding identity. |
| `embedding_timeout_secs` | unset (120 s; 300 s for `copilot`) | `AI_MEMORY_EMBEDDING_TIMEOUT_SECS` | Per-request timeout for the HTTP embedders. A search waits this long for its query vector before it falls back to FTS5. Must be at least 1. |
| `embedding_fallback_api_key_envs` | `[]` | - | Names of environment variables with reserve API keys for the same embedding provider, tried in order when a key reports exhausted credit, quota or a rate limit. See [embedding API key fallback](llm-provider-fallback.md#embedding-api-key-fallback). |
| `contradiction_band_min` | `0.4` (`DEFAULT_CONTRADICTION_SIM_LOW`) | `AI_MEMORY_CONTRADICTION_BAND_MIN` | Lower edge, inclusive, of the cosine band `memory_lint` uses to flag likely contradictions. |
| `contradiction_band_max` | `0.75` (`DEFAULT_CONTRADICTION_SIM_HIGH`) | `AI_MEMORY_CONTRADICTION_BAND_MAX` | Upper edge, exclusive, of that band. At or above it, two pages count as near-duplicates. |

## `[[llm_fallbacks]]`

An array of tables. Each entry is tried in order after the primary provider, only when a call fails transiently or the provider reports exhausted credit, quota or billing (see [`llm-provider-fallback.md`](llm-provider-fallback.md#credit-and-quota-exhaustion)). The default is an empty list. Config load rejects an entry with no provider or model. The list has no environment form.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `provider` | empty (required) | - | Provider for this candidate, using the same names as `llm_provider`. |
| `model` | empty (required) | - | Model id for this candidate. |
| `base_url` | unset | - | Endpoint override for this candidate. Required for `openai-compat`. |
| `api_key_env` | unset | - | Name of the environment variable holding this candidate's key. Required unless the provider has a native credential source. `copilot` and `anthropic-oauth` use the named key instead of their native token; `openai-oauth`, `codex`, `cursor` and `vertex` reject it. |
| `headers` | `[]` | - | Extra HTTP headers for this candidate only, in the `llm_headers` format. They are layered over `llm_headers`, and a header named in both takes this entry's value (names compare case-insensitively). Validated like `llm_headers`, and values are never logged. |
| `reasoning_effort` | unset (the chain's value) | - | Reasoning effort for this candidate only, with the `llm_reasoning_effort` values. Unset takes the chain's value: `llm_reasoning_effort` here, the task's `reasoning_effort` in `[[llm.<task>.fallbacks]]`. |

## `[llm.<task>]`

Each optional task profile selects a separate provider chain. The task keys are
`consolidation`, `bootstrap`, `auto_improve`, `experience`, `dream`, `lint`,
`profile`, `rerank` and `query_answer`. The last covers both
`memory_query(answer=true)` and `memory_explore`. Scheduled lint is
rule-only unless `[maintenance] lint_llm_interval_secs` turns on the LLM pass,
which uses the `lint` provider.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `provider` | required, nonblank | `AI_MEMORY_LLM__<TASK>__PROVIDER` | Provider name, using the same names as `llm_provider`. |
| `model` | selected provider's default | `AI_MEMORY_LLM__<TASK>__MODEL` | Model override for this task; required for `openai-compat`. |
| `base_url` | selected provider's default | `AI_MEMORY_LLM__<TASK>__BASE_URL` | Endpoint override; required for `openai-compat`. The global endpoint is not inherited. |
| `api_key_env` | provider's normal credential source | `AI_MEMORY_LLM__<TASK>__API_KEY_ENV` | Name of the environment variable holding the credential, never the credential itself. |
| `headers` | `[]` | - | Extra HTTP headers for this task's primary, layered over `llm_headers` like a fallback entry's `headers`. |
| `reasoning_effort` | unset (`llm_reasoning_effort`) | `AI_MEMORY_LLM__<TASK>__REASONING_EFFORT` | Reasoning effort for this task's primary and for each of its fallbacks that sets none of its own, with the `llm_reasoning_effort` values. Replaces `llm_reasoning_effort` for this task only. |
| `fallbacks` | `[]` | - | Ordered fallback profiles, with the same fields and requirements as `[[llm_fallbacks]]`. A fallback without `reasoning_effort` takes the task's value. |

Replace `<TASK>` with an uppercase task key, for example
`AI_MEMORY_LLM__BOOTSTRAP__PROVIDER`. Fallback lists are config-only.
`openai-compat` requires both `model` and `base_url`. OpenAI OAuth, Codex,
Cursor and Vertex use their native login files, CLI or ADC and reject
`api_key_env`.
An unset task shares the same default provider instance and chain; if no default
exists, it has no provider. A task profile works independently when the global
provider is unset. Its chain contains only its primary and its own fallbacks;
global fallbacks are not appended. A missing explicitly named credential fails
`ai-memory serve` startup instead of inheriting the default credential. Timeout
and compatibility settings remain global, while global `llm_headers` is layered
under per-task and per-fallback `headers`. Reasoning effort is resolved per
candidate: the candidate's own `reasoning_effort`, then the task's, then
`llm_reasoning_effort`. `none` is a value sent to the provider, not "unset", so
a task cannot return to the model default while `llm_reasoning_effort` is set.
`reasoning_effort` does not create a profile: a table (or environment form)
without `provider` fails config load, so changing only the effort of a task
means repeating its provider settings, and that task then drops the global
fallbacks. See [`llm-provider-fallback.md`](llm-provider-fallback.md) for an
example.

## `[rerank_endpoint]`

The explicit destination for `reranker = "rerank-api"`, and the opt-in gateway for `reranker = "decisions-choice"` and `reranker = "gemini-decisions"`. Unset by default. The other rerankers ignore it, with a startup warning. Nothing in it is inferred from another provider's settings: a set table without `url` or `model` refuses `ai-memory serve` startup, and a credential is sent only when `api_key_env` names one (for `gemini-decisions`, the keys [`gemini_decisions_api_key_envs`](#top-level-keys) lists are sent too, taking turns with it).

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `url` | unset (required once the table is set) | `AI_MEMORY_RERANK_ENDPOINT__URL` | Full endpoint URL, used as written with its path (for example `https://api.cohere.com/v2/rerank`). Must be `https`, or `http` to a loopback IP literal; userinfo, a query or a fragment refuse startup. |
| `model` | unset (required once the table is set) | `AI_MEMORY_RERANK_ENDPOINT__MODEL` | Model sent with every request. For a `decisions-choice` gateway it may be an alias; a different model name in the response is accepted and logged. |
| `api_key_env` | unset | `AI_MEMORY_RERANK_ENDPOINT__API_KEY_ENV` | Name of the environment variable holding the credential, never the credential itself (sent as `Authorization: Bearer` for `rerank-api` and `decisions-choice`, or `x-goog-api-key` for `gemini-decisions`). Required unless `url` is a loopback IP. A named variable that is missing or empty refuses startup. |

`rerank-api` sends `{"model", "query", "documents", "top_n"}` and reads `results[].index` and `results[].relevance_score`, the shape of Cohere's v2 rerank API, which Jina, vLLM and OpenRouter's `/api/v1/rerank` also serve. Voyage's own API and Text Embeddings Inference's native `/rerank` use other field names. Scores must lie in `[0, 1]` (Cohere documents them as normalized), so `min_relevance` can use them; a response with raw logits, a missing, duplicate or out-of-range index keeps the fused order.

## `[[admission_webhooks]]`

An array of tables, defined by `WebhookConfig` in `ai-memory-wiki`. The default is an empty list, which attaches no chain.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `name` | required | `AI_MEMORY_ADMISSION_WEBHOOKS_JSON` | Stable identifier used in loop-prevention skip lists and log fields. |
| `url` | required | `AI_MEMORY_ADMISSION_WEBHOOKS_JSON` | HTTP endpoint the payload is POSTed to. |
| `timeout_ms` | `2000` | `AI_MEMORY_ADMISSION_WEBHOOKS_JSON` | Per-request timeout in milliseconds. |
| `failure_policy` | `ignore` | `AI_MEMORY_ADMISSION_WEBHOOKS_JSON` | `ignore` logs a warning and continues. `reject` aborts the write. |
| `events` | required | `AI_MEMORY_ADMISSION_WEBHOOKS_JSON` | Operations the webhook subscribes to. An empty list means it never fires. |
| `blocking` | `true` | `AI_MEMORY_ADMISSION_WEBHOOKS_JSON` | `true` runs inside the write path and can change the page. `false` fires after the page lands and ignores the response. |
| `projects` | `[]` (every project) | `AI_MEMORY_ADMISSION_WEBHOOKS_JSON` | `workspace/project` entries the webhook is told about. A workspace-wide event matches by workspace. A malformed entry stops the server. |
| `headers` | `[]` | `AI_MEMORY_ADMISSION_WEBHOOKS_JSON` | Extra request headers, each `{ name, value_file }`. The file is read once at server start (relative paths resolve against the data dir) and its value is never logged. Reserved names (`Content-Type`, `Content-Length`, `Host`, `X-Memory-Op`) and a missing or empty file stop the server. |

`AI_MEMORY_ADMISSION_WEBHOOKS_JSON` takes a JSON array of these entries and replaces the list from the file. Valid `events` are `write_page`, `consolidate`, `delete`, `delete_event_ledger`, `purge_project`, `purge_session`, `purge_workspace`, `move_project`, `move_session`, `handoff_begin`, `handoff_accept`, `handoff_cancel`, `message_send`, `message_pop` and `message_cancel`.

## `[run]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `require_server` | `false` | `AI_MEMORY_RUN_REQUIRE_SERVER` | Fail a managed launch when the server is unreachable. The variable can only turn it on. |
| `exit_prompt` | `true` | `AI_MEMORY_RUN_EXIT_PROMPT` | Offer the switch and rerun menu after a successful interactive session. `ai-memory run --no-exit-prompt` skips it for one launch. |
| `launch_probe_timeout_ms` | `2000` | `AI_MEMORY_RUN_LAUNCH_PROBE_TIMEOUT_MS` | How long a managed launch's `GET /healthz` probe waits for an answer. 100 to 30000. |
| `launch_probe_retries` | `0` | `AI_MEMORY_RUN_LAUNCH_PROBE_RETRIES` | Extra launch probes after one gets no answer, 100 ms then 200 ms apart. Any HTTP answer stops them; the workstream request is never retried. 0 to 2. |
| `jail_bearer_token_file` | none | `AI_MEMORY_RUN__JAIL_BEARER_TOKEN_FILE` | File with a least-privilege bearer (an `aim_` API key) that `run --jail` passes into ai-jail as `AI_MEMORY_AUTH_TOKEN`; relative to the data dir. Refused when missing, blank, or the `[auth]` bearer. An environment `AI_MEMORY_AUTH_TOKEN` wins; an environment `AI_MEMORY_SERVER_URL` disables it. |
| `profiles.<name>.env` | none | - | Named table of string environment overrides, selected with `ai-memory run --profile <name>`. |

Profile names use 1 to 64 ASCII letters, digits, `.`, `_` or `-`. A config holds at most 128 profiles, each with at most 128 entries. A key is at most 256 bytes and a value at most 64 KiB.

## `[sessions]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `idle_end_after_hours` | `0` (off) | `AI_MEMORY_SESSIONS__IDLE_END_AFTER_HOURS` | Hours of silence after which the maintenance tick ends an open session that never got a SessionEnd. A nonzero value replaces the forget sweep's 48-hour session closure. 0 or 1 to 8760. |

## `[decay]`

The defaults for `lambda` through `hard_delete_after_days` come from `ai_memory_store::DecayParams::default()`.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `lambda` | `0.02` | `AI_MEMORY_DECAY__LAMBDA` | Per-day decay rate of page retention. |
| `sigma` | `0.6` | `AI_MEMORY_DECAY__SIGMA` | Magnitude of the access reinforcement. |
| `mu` | `0.04` | `AI_MEMORY_DECAY__MU` | Per-day decay of the access reinforcement. |
| `salience_default` | `1.0` | `AI_MEMORY_DECAY__SALIENCE_DEFAULT` | Default page salience. |
| `cold_threshold` | `0.20` | `AI_MEMORY_DECAY__COLD_THRESHOLD` | Retention score below which a page is evicted. |
| `hard_delete_after_days` | `180` | `AI_MEMORY_DECAY__HARD_DELETE_AFTER_DAYS` | Grace period before an evicted version chain is deleted permanently. |
| `breadth_weight` | `0.0` | `AI_MEMORY_DECAY__BREADTH_WEIGHT` | Weight for the number of distinct authenticated readers of a page. |
| `observation_retention_days` | `0` (off) | `AI_MEMORY_DECAY__OBSERVATION_RETENTION_DAYS` | Age past which a consolidated session's raw observations may be pruned, in each project only while it holds a live page of that session. Irreversible. |
| `token_call_tool_retention_days` | `0` (off) | `AI_MEMORY_DECAY__TOKEN_CALL_TOOL_RETENTION_DAYS` | Age past which tool references of calls in closed sessions are pruned within the project. Calls and session totals remain. |
| `observation_prune_batch` | `5000` (`DEFAULT_OBSERVATION_PRUNE_BATCH`) | `AI_MEMORY_DECAY__OBSERVATION_PRUNE_BATCH` | Observation rows deleted per prune transaction. |
| `ledger_retention_months` | `0` (off) | `AI_MEMORY_DECAY__LEDGER_RETENTION_MONTHS` | Whole UTC months after a month ends before the sweep deletes its `log-YYYY-MM.md` ledger. |
| `compact_cold_episodic` | `false` | `AI_MEMORY_DECAY__COMPACT_COLD_EPISODIC` | Compact a cold episodic page to its abstract, summary and keep-token set instead of evicting it. |
| `dedup_cold_clusters` | `false` | `AI_MEMORY_DECAY__DEDUP_COLD_CLUSTERS` | Collapse near-duplicate cold episodic pages to one survivor. Needs an embedder. |
| `dedup_min_pts` | `0` (uses 2, `DEFAULT_DEDUP_MIN_PTS`) | `AI_MEMORY_DECAY__DEDUP_MIN_PTS` | DBSCAN density floor for the dedup pass. |
| `dedup_max_eps` | `0.0` (uses 0.15, `DEFAULT_DEDUP_MAX_EPS`) | `AI_MEMORY_DECAY__DEDUP_MAX_EPS` | Ceiling on the adaptive eps, as cosine distance. Lower merges less. |

## `[decay.half_life_days]`

Per-tier half-lives in days. A tier that sets one decays at `ln(2) / days`. A tier that leaves it unset keeps `decay.lambda`. Each value must be finite and above zero.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `working` | unset | `AI_MEMORY_DECAY__HALF_LIFE_DAYS__WORKING` | Half-life for `working` tier pages. |
| `episodic` | unset | `AI_MEMORY_DECAY__HALF_LIFE_DAYS__EPISODIC` | Half-life for `episodic` tier pages. |
| `semantic` | unset | `AI_MEMORY_DECAY__HALF_LIFE_DAYS__SEMANTIC` | Half-life for `semantic` tier pages. |
| `procedural` | unset | `AI_MEMORY_DECAY__HALF_LIFE_DAYS__PROCEDURAL` | Half-life for `procedural` tier pages. |

## `[maintenance]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `enabled` | `true` | `AI_MEMORY_MAINTENANCE__ENABLED` | Master switch for scheduled server jobs. |
| `forget_sweep_interval_secs` | `86400` | `AI_MEMORY_MAINTENANCE__FORGET_SWEEP_INTERVAL_SECS` | Interval of the retention forget sweep. 0 disables the job. |
| `lint_interval_secs` | `86400` | `AI_MEMORY_MAINTENANCE__LINT_INTERVAL_SECS` | Interval of rule-based wiki lint. 0 disables the job. |
| `lint_llm_interval_secs` | `0` (off) | `AI_MEMORY_MAINTENANCE__LINT_LLM_INTERVAL_SECS` | Interval of lint with the LLM contradiction pass across every project. Off by default because it calls the `lint` provider; skipped with one warning when no provider is configured. |
| `embedding_backfill_interval_secs` | `0` (off) | `AI_MEMORY_MAINTENANCE__EMBEDDING_BACKFILL_INTERVAL_SECS` | Delay between periodic embedding backfills. The first delay starts after startup backfill finishes. Periodic backfill is off by default because it may call a paid provider. |
| `reconcile_tombstones_deleted_pages` | `false` | `AI_MEMORY_MAINTENANCE__RECONCILE_TOMBSTONES_DELETED_PAGES` | Let the watcher tombstone an OKF-imported page whose file stayed missing on two consecutive passes. |

## `[dream]`

A zero in a numeric key selects the built-in default named in the Default cell.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `enabled` | `false` | `AI_MEMORY_DREAM__ENABLED` | Master switch for the LLM pass that rewrites and merges clusters of cold pages. |
| `interval_secs` | `3600` | `AI_MEMORY_DREAM__INTERVAL_SECS` | How often the scheduler considers a run. 0 uses 3600. |
| `idle_window_secs` | `0` (uses 300, `DEFAULT_DREAM_IDLE_WINDOW_SECS`) | `AI_MEMORY_DREAM__IDLE_WINDOW_SECS` | Quiet seconds required before a run starts, and after which returning activity cancels it. |
| `min_pts` | `0` (uses 2, `DEFAULT_DEDUP_MIN_PTS`) | `AI_MEMORY_DREAM__MIN_PTS` | DBSCAN density floor. |
| `max_eps` | `0.0` (uses 0.15, `DEFAULT_DEDUP_MAX_EPS`) | `AI_MEMORY_DREAM__MAX_EPS` | Ceiling on eps, as cosine distance. Lower merges less. |
| `max_clusters_per_run` | `0` (uses 8, `DEFAULT_DREAM_MAX_CLUSTERS_PER_RUN`) | `AI_MEMORY_DREAM__MAX_CLUSTERS_PER_RUN` | Clusters rewritten in one run. |
| `min_cold_pages` | `0` (uses 2, `DEFAULT_DREAM_MIN_COLD_PAGES`) | `AI_MEMORY_DREAM__MIN_COLD_PAGES` | Cold pages needed before a run does work. |

## `[retrieval]`

The defaults come from `ai_memory_store::RetrievalTuning::default()`.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `query_intent` | `false` | `AI_MEMORY_RETRIEVAL__QUERY_INTENT` | Route queries that ask for a past session so session pages skip the kind and tier authority penalty they normally pay. |
| `session_recall_bonus` | `0.25` | `AI_MEMORY_RETRIEVAL__SESSION_RECALL_BONUS` | Extra authority for session pages when the routing fires, on top of cancelling that penalty. |
| `abstract_vectors` | `false` | `AI_MEMORY_RETRIEVAL__ABSTRACT_VECTORS` | Add the L0 abstract embedding stream to the rank fusion. Only pages whose frontmatter carries an `abstract:` feed it, and only an agent writes that line (the optional `abstract` field to `memory_write_page`/`memory_patch_page`); consolidation, the dream pass and the forget sweep never add it, so on a default install the stream ranks only hand-written abstracts. |
| `belief_authority_weight` | `0.0` | `AI_MEMORY_RETRIEVAL__BELIEF_AUTHORITY_WEIGHT` | Weight of a page's evidence-derived confidence in its authority. 0 is inert and negatives clamp to 0. |
| `observation_stream` | `true` | `AI_MEMORY_RETRIEVAL__OBSERVATION_STREAM` | Add the observation evidence stream, where matching observation bodies vote for their session's page. |
| `feedback_demotion` | `0.0` | `AI_MEMORY_RETRIEVAL__FEEDBACK_DEMOTION` | Authority subtracted from a page whose current version carries open `stale`/`wrong` feedback, until a rewrite clears it. 0 is inert and negatives clamp to 0. |
| `query_signal_weight` | `0.0` | `AI_MEMORY_RETRIEVAL__QUERY_SIGNAL_WEIGHT` | Similarity-capped authority boost from (query → page) associations captured when a session-aware caller with write access read a query hit or marked it helpful; `not_helpful` withdraws one and a session purge deletes its rows. 0 disables both capture and boost. |
| `tool_result_weight` | `0.85` | `AI_MEMORY_RETRIEVAL__TOOL_RESULT_WEIGHT` | Bounded authority multiplier (`0.0..=1.0`; rejected at startup if out of range) applied to pages whose stored `trust_class` is `tool_result`, keeping `operator_authored` and `model_generated` pages ahead of equally-matching tool-output pages while keeping sole-matching `tool_result` pages reachable. `1.0` disables demotion. |
| `vector_min_cosine` | `0.0` | `AI_MEMORY_RETRIEVAL__VECTOR_MIN_COSINE` | Minimum cosine similarity (`0.0..=1.0`; rejected at startup if out of range) a vector-stream hit needs to contribute to RRF fusion. `0.0` disables the floor and keeps the previous behaviour (the vector streams answer every query once any page has an embedding). A positive value drops dissimilar vector hits; the right value is corpus- and model-specific, so it ships inert until measured. |
| `default_result_limit` | _unset_ | `AI_MEMORY_RETRIEVAL__DEFAULT_RESULT_LIMIT` | Default number of hits `memory_query` returns when a call gives no explicit `limit`. `1..=100`; rejected at startup if out of range. Unset keeps the built-in 10. A project's own `[retrieval] default_result_limit` marker value overrides this, and an explicit per-call `limit` overrides both. |
| `min_relevance` | _unset_ | `AI_MEMORY_RETRIEVAL__MIN_RELEVANCE` | Lowest calibrated reranker relevance a `memory_query` hit may have when a call gives no explicit `min_relevance`; lower-scoring hits are excluded before the count limit. `0.0..=1.0`; rejected at startup if out of range. Unset applies no floor. Needs a configured reranker — a query that resolves a floor with none available is rejected. A project's own `[retrieval] min_relevance` marker value overrides this, and an explicit per-call `min_relevance` overrides both. |
| `record_history` | `false` | `AI_MEMORY_RETRIEVAL__RECORD_HISTORY` | Record each single-project `memory_query` call to a per-session retrieval history the read-only `/web` dashboard and `GET /api/v1/.../sessions/{id}/retrievals` render (query, scope, streams, effective filters, duration, result count, and each returned page's path/version/relevance/explanation). Off by default; turning it off never disables retrieval. |
| `history_retention_per_session` | _unset_ | `AI_MEMORY_RETRIEVAL__HISTORY_RETENTION_PER_SESSION` | Newest-N retrieval records kept per `(workspace, project, session)` when `record_history` is on. Unset keeps the built-in default (500); a value must be at least 1 (0 is rejected at startup). |

## `[search.fts]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `stopwords` | unset (the built-in English list) | `AI_MEMORY_SEARCH_FTS_STOPWORDS` (comma separated, blank ignored) | Words dropped from a bare natural-language query. `[]` turns the filter off. A list replaces the built-in one. |
| `turkish_fold` | `false` | `AI_MEMORY_SEARCH__FTS__TURKISH_FOLD` | Expand Turkish dotless-i / dotted-i (`ı` ↔ `i`) variants in bare natural-language FTS queries. |

## `[query_answer]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `max_context_tokens` | unset (no limit) | `AI_MEMORY_QUERY_ANSWER__MAX_CONTEXT_TOKENS` | Estimated token budget for the evidence `memory_query(answer=true)` sends to the model. Each UTF-8 byte counts as one token. Omitted or clipped evidence is reported in `answer_context`, and zero or a too-small value prevents synthesis. |

## `[slots]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `per_user` | `false` | `AI_MEMORY_SLOTS__PER_USER` | Namespace engine-written slots under the operator who produced them and inject only shared plus own slots. |

## `[consolidation]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `verbatim_residue` | `false` | `AI_MEMORY_CONSOLIDATION__VERBATIM_RESIDUE` | Add bounded literal excerpts of observations the normal projection omitted or truncated. |
| `max_input_tokens` | `100000` (`DEFAULT_CONSOLIDATION_MAX_INPUT_TOKENS`) | `AI_MEMORY_CONSOLIDATION__MAX_INPUT_TOKENS` | Approximate token target for the whole consolidation prompt. |
| `max_output_tokens` | `32000` (`DEFAULT_CONSOLIDATION_MAX_OUTPUT_TOKENS`) | `AI_MEMORY_CONSOLIDATION__MAX_OUTPUT_TOKENS` | Maximum tokens the provider may generate for one consolidation response. |
| `chunk_input_tokens` | `0` (off) | `AI_MEMORY_CONSOLIDATION__CHUNK_INPUT_TOKENS` | Per-stage map-reduce packing target in the same approximate token unit as `max_input_tokens`; every call stays under the `max_input_tokens` ceiling, and the pipeline runs only when the projection would lose evidence. |
| `input_token_safety_margin` | `0.8` (`DEFAULT_CONSOLIDATION_INPUT_TOKEN_SAFETY_MARGIN`) | `AI_MEMORY_CONSOLIDATION__INPUT_TOKEN_SAFETY_MARGIN` | Multiplier on the input budget, above 0 and at most 1. |
| `output_language` | unset (follows the input's dominant language) | `AI_MEMORY_CONSOLIDATION__OUTPUT_LANGUAGE` | Force the natural language of generated memory prose (for example `English`); evidence, code and paths stay verbatim. At most 40 characters, single line. |
| `outage_pause_initial_secs` | `60` | `AI_MEMORY_CONSOLIDATION__OUTAGE_PAUSE_INITIAL_SECS` | First pause of the session consolidation queue when no provider can answer and at least one is out of service; it doubles with each further outage in a row. `0` turns the pause off. |
| `outage_pause_max_secs` | `600` | `AI_MEMORY_CONSOLIDATION__OUTAGE_PAUSE_MAX_SECS` | Longest such pause, provider retry hints included. `0` turns the pause off. |

## `[auto_improve]`

The defaults named `DEFAULT_AUTO_IMPROVE_*` are constants in `ai-memory-consolidate`.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `require_approval` | `false` | `AI_MEMORY_AUTO_IMPROVE__REQUIRE_APPROVAL` | Keep proposals pending until an admin approves them. |
| `require_approval_prefixes` | `[]` | `AI_MEMORY_AUTO_IMPROVE__REQUIRE_APPROVAL_PREFIXES` (JSON array, e.g. `["_rules/"]`; a bare string or comma list is refused at load) | Path prefixes whose proposals stay pending even with `require_approval` false; the rest are approved. Entries must end with `/` and not start with `/` (refused at load); blank entries are ignored. |
| `on_session_end` | `false` | `AI_MEMORY_AUTO_IMPROVE__ON_SESSION_END` | Has no effect; accepted so existing configs keep loading. `[auto_improve.scheduler]` reviews completed sessions. |
| `min_observations` | `8` (`DEFAULT_AUTO_IMPROVE_MIN_OBSERVATIONS`) | `AI_MEMORY_AUTO_IMPROVE__MIN_OBSERVATIONS` | Observations a session needs before it is reviewed. |
| `min_session_duration_secs` | `120` (`DEFAULT_AUTO_IMPROVE_MIN_SESSION_DURATION_SECS`) | `AI_MEMORY_AUTO_IMPROVE__MIN_SESSION_DURATION_SECS` | Minimum span between first and last observation before review. |
| `min_confidence` | `0.75` (`DEFAULT_AUTO_IMPROVE_MIN_CONFIDENCE`) | `AI_MEMORY_AUTO_IMPROVE__MIN_CONFIDENCE` | Lowest model confidence validation accepts. |
| `max_input_tokens` | `24000` (`DEFAULT_AUTO_IMPROVE_MAX_INPUT_TOKENS`) | `AI_MEMORY_AUTO_IMPROVE__MAX_INPUT_TOKENS` | Approximate bytes/4 budget for one complete session-review input, including the system prompt, response schema and envelope reserve. |
| `max_output_tokens` | `16000` (`DEFAULT_AUTO_IMPROVE_MAX_OUTPUT_TOKENS`) | `AI_MEMORY_AUTO_IMPROVE__MAX_OUTPUT_TOKENS` | Output tokens the server requests per session review (minimum 1). Applies to scheduled, CLI and MCP reviews. |
| `max_proposals_per_run` | `5` (`DEFAULT_AUTO_IMPROVE_MAX_PROPOSALS`) | `AI_MEMORY_AUTO_IMPROVE__MAX_PROPOSALS_PER_RUN` | Validated proposals returned from one run. |
| `max_patchable_pages` | `8` (`DEFAULT_AUTO_IMPROVE_MAX_PATCHABLE_PAGES`) | `AI_MEMORY_AUTO_IMPROVE__MAX_PATCHABLE_PAGES` | Existing pages included as context for patch proposals. |
| `patchable_page_prefixes` | `["_rules/", "procedures/"]` (`DEFAULT_AUTO_IMPROVE_PATCHABLE_PAGE_PREFIXES`) | `AI_MEMORY_AUTO_IMPROVE__PATCHABLE_PAGE_PREFIXES` | Wiki folder prefixes whose page bodies the reviewer may read. |
| `max_patchable_body_chars` | `8000` (`DEFAULT_AUTO_IMPROVE_MAX_PATCHABLE_BODY_CHARS`) | `AI_MEMORY_AUTO_IMPROVE__MAX_PATCHABLE_BODY_CHARS` | Body characters rendered per patchable page. |
| `max_edits_per_proposal` | `5` (`DEFAULT_AUTO_IMPROVE_MAX_EDITS_PER_PROPOSAL`) | `AI_MEMORY_AUTO_IMPROVE__MAX_EDITS_PER_PROPOSAL` | Patch edits in one proposal. |
| `max_edit_content_chars` | `4000` (`DEFAULT_AUTO_IMPROVE_MAX_EDIT_CONTENT_CHARS`) | `AI_MEMORY_AUTO_IMPROVE__MAX_EDIT_CONTENT_CHARS` | Content characters in one patch edit. |
| `max_changed_chars_per_proposal` | `12000` (`DEFAULT_AUTO_IMPROVE_MAX_CHANGED_CHARS_PER_PROPOSAL`) | `AI_MEMORY_AUTO_IMPROVE__MAX_CHANGED_CHARS_PER_PROPOSAL` | Aggregate changed characters in one patch proposal. |
| `max_patch_edits_per_run` | `8` (`DEFAULT_AUTO_IMPROVE_MAX_PATCH_EDITS_PER_RUN`) | `AI_MEMORY_AUTO_IMPROVE__MAX_PATCH_EDITS_PER_RUN` | Patch edits accepted across one review run. |
| `max_rejection_context` | `50` (`DEFAULT_AUTO_IMPROVE_MAX_REJECTION_CONTEXT`) | `AI_MEMORY_AUTO_IMPROVE__MAX_REJECTION_CONTEXT` | Recent rejection-buffer entries rendered into the prompt. |
| `rejection_context_days` | `180` (`DEFAULT_AUTO_IMPROVE_REJECTION_CONTEXT_DAYS`) | `AI_MEMORY_AUTO_IMPROVE__REJECTION_CONTEXT_DAYS` | Maximum age in days of a rejection-buffer entry in the prompt. |
| `max_final_body_chars` | `32000` (`DEFAULT_AUTO_IMPROVE_MAX_FINAL_BODY_CHARS`) | `AI_MEMORY_AUTO_IMPROVE__MAX_FINAL_BODY_CHARS` | Largest materialized body a proposal may produce. Code caps it at 32000, so a higher value has no effect. |
| `max_rule_page_tokens` | `2000` (`DEFAULT_AUTO_IMPROVE_MAX_RULE_PAGE_TOKENS`) | `AI_MEMORY_AUTO_IMPROVE__MAX_RULE_PAGE_TOKENS` | Approximate tokens allowed in one `_rules/` page. |
| `max_procedure_page_tokens` | `2000` (`DEFAULT_AUTO_IMPROVE_MAX_PROCEDURE_PAGE_TOKENS`) | `AI_MEMORY_AUTO_IMPROVE__MAX_PROCEDURE_PAGE_TOKENS` | Approximate tokens allowed in one `procedures/` page. |
| `include_raw_fallback` | `false` | `AI_MEMORY_AUTO_IMPROVE__INCLUDE_RAW_FALLBACK` | Let the reviewer include raw observation fallback details. |
| `include_global_titles` | `false` | `AI_MEMORY_AUTO_IMPROVE__INCLUDE_GLOBAL_TITLES` | List the reserved `_global` scope's page titles to the reviewer, read-only, and reject full-page proposals that reuse their paths or titles. |
| `proposal_actor` | `auto_improve` (`DEFAULT_AUTO_IMPROVE_PROPOSAL_ACTOR`) | `AI_MEMORY_AUTO_IMPROVE__PROPOSAL_ACTOR` | Synthetic actor recorded as the author of autonomous proposals. |
| `pending_path` | `_pending/auto-improve` (`DEFAULT_AUTO_IMPROVE_PENDING_PATH`) | `AI_MEMORY_AUTO_IMPROVE__PENDING_PATH` | Wiki-relative folder for non-indexed pending proposal files. |

## `[auto_improve.eval]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `enabled` | `false` | `AI_MEMORY_AUTO_IMPROVE__EVAL__ENABLED` | Turn on the proposal evaluation gate. |
| `command` | empty | `AI_MEMORY_AUTO_IMPROVE__EVAL__COMMAND` | Executable plus whitespace-separated arguments, run directly without a shell. |
| `builtin` | empty | `AI_MEMORY_AUTO_IMPROVE__EVAL__BUILTIN` | Scorer run in process instead of `command`. The only value is `structure`. Set `builtin` or `command`, not both. |
| `timeout_secs` | `120` | `AI_MEMORY_AUTO_IMPROVE__EVAL__TIMEOUT_SECS` | Timeout per proposal eval command. |
| `targets` | `["_rules", "procedures"]` (`default_auto_improve_eval_targets`) | `AI_MEMORY_AUTO_IMPROVE__EVAL__TARGETS` | Wiki path prefixes that require the eval when it is enabled. |
| `min_delta` | `0.0` | `AI_MEMORY_AUTO_IMPROVE__EVAL__MIN_DELTA` | Required `score_after` minus `score_before` when scores are present. |

## `[auto_improve.scheduler]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `enabled` | `true` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__ENABLED` | Review newly completed sessions in the background. |
| `interval_secs` | `3600` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__INTERVAL_SECS` | Scheduler cadence. 0 disables the scheduler and keeps manual runs. |
| `max_sessions_per_tick` | `1` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__MAX_SESSIONS_PER_TICK` | Sessions reviewed per project in one tick. 0 disables the scheduler. |
| `min_session_age_secs` | `600` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__MIN_SESSION_AGE_SECS` | Minimum age after SessionEnd before a session is eligible. |
| `experience_every_sessions` | `0` (off) | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__EXPERIENCE_EVERY_SESSIONS` | Run the cross-session experience pass after this many new completed sessions per project. |
| `experience_sessions` | `10` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__EXPERIENCE_SESSIONS` | Recent session summary pages one experience pass reads. |

## `[auto_improve.scheduler.experience_entropy_filter]`

Defined by `EntropyFilterConfig` in `ai-memory-consolidate`. A skipped page is left alone and never deleted.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `enabled` | `false` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__EXPERIENCE_ENTROPY_FILTER__ENABLED` | Skip low-information session pages in the experience pass. |
| `min_chars` | `16` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__EXPERIENCE_ENTROPY_FILTER__MIN_CHARS` | Minimum non-whitespace characters. Shorter text is skipped as near-empty. |
| `min_entropy_bits_per_char` | `2.0` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__EXPERIENCE_ENTROPY_FILTER__MIN_ENTROPY_BITS_PER_CHAR` | Minimum Shannon entropy per character. Finite and at least 0. |
| `max_repetition_ratio` | `0.7` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__EXPERIENCE_ENTROPY_FILTER__MAX_REPETITION_RATIO` | Repetition ratio (`1 - distinct_tokens / total_tokens`) above which text with fewer than 32 different tokens is skipped. 0.0 to 1.0. |
| `repetition_min_tokens` | `6` | `AI_MEMORY_AUTO_IMPROVE__SCHEDULER__EXPERIENCE_ENTROPY_FILTER__REPETITION_MIN_TOKENS` | Token count a body needs before the repetition check applies. |

## `[handoff]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `claim_on_session_start` | `true` | `AI_MEMORY_HANDOFF__CLAIM_ON_SESSION_START` | Claim a pending handoff automatically at SessionStart. `false` renders a notice and waits for `memory_handoff_accept`. With `true`, a managed start still offers a manual handoff of uncertain origin instead of claiming it (#2620). |
| `deliver_on_session_start` | `true` | `AI_MEMORY_HANDOFF__DELIVER_ON_SESSION_START` | Deliver a pending handoff at session start (claiming it when `claim_on_session_start` is on). `false` suppresses delivery; the baton stays open for `memory_handoff_accept`. A project marker's `[handoff] deliver_on_session_start` overrides it. |
| `create_on_session_end` | `true` | `AI_MEMORY_HANDOFF__CREATE_ON_SESSION_END` | Create an automatic open handoff when an unmanaged session ends. A hook client running with `AI_MEMORY_AUTO_HANDOFF=off` skips it for that execution only, and `AI_MEMORY_LINEAGE` keeps the baton inside one conversation when a folder hosts several (env-only; see `docs/usage.md`). |

## `[messaging]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `inbox_capacity` | `256` | `AI_MEMORY_MESSAGING__INBOX_CAPACITY` | Pending or held messages one project inbox may hold before new sends are refused, from 1 to 4096, for every project on the server. Lowering it keeps existing mail. `memory_briefing` reports usage as `inbox_capacity`. Unrelated to a project marker's `[messaging]` table. |
| `environment` | unset | `AI_MEMORY_MESSAGING__ENVIRONMENT` | Client side: the environment label (`[a-z0-9][a-z0-9._-]{0,63}`) that `ai-memory message pop` and `message list --claimable-only` declare when `--environment` is not given, to receive mail sent `to_environment` that label. Routing inside an inbox the caller may already pop, not identity; the server never reads it. |

## `[recovery]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `deliver_on_session_start` | `true` | `AI_MEMORY_RECOVERY__DELIVER_ON_SESSION_START` | Deliver the unfinished-session recovery snapshot and its backfill marker at session start. `false` skips only that snapshot. A project marker's `[recovery] deliver_on_session_start` overrides it. |

## `[profile]`

Defined by `ProfileSettings` in `ai-memory-core`.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `enabled` | `auto` | `AI_MEMORY_PROFILE__ENABLED` | `auto`, `true` or `false`. Auto turns the profile on for a single-operator server and off for a multi-user one. |
| `share` | `auto` | `AI_MEMORY_PROFILE__SHARE` | Where the profile lives: `auto`, `global`, `workspace`, `user` or `off`. |
| `min_projects` | `2` (`DEFAULT_MIN_PROJECTS`) | `AI_MEMORY_PROFILE__MIN_PROJECTS` | Distinct projects a choice must appear in to become an entry. |
| `min_sessions` | `2` (`DEFAULT_MIN_SESSIONS`) | `AI_MEMORY_PROFILE__MIN_SESSIONS` | Distinct corroborating sessions or curated sources (`>= 1`) a project-scoped statement needs before automatic harvesting promotes it into `profile/`. |
| `do_not_record` | `[]` | `AI_MEMORY_PROFILE__DO_NOT_RECORD` | Server-wide topics or phrases (TOML list or comma-separated env string) that automatic profile harvesting never sends to the LLM classifier, stores in `profile_candidates`, or converges into `profile/`. Per-profile exclusions can also live in `profile/_do_not_record.md`. |
| `inject_on_session_start` | `true` | `AI_MEMORY_PROFILE__INJECT_ON_SESSION_START` | Deliver the profile digest at SessionStart. |
| `digest_max_bytes` | `3000` (`DEFAULT_DIGEST_MAX_BYTES`) | `AI_MEMORY_PROFILE__DIGEST_MAX_BYTES` | Digest budget in UTF-8 bytes, clamped to 1500 through 12000. |
| `baseline_max_bytes` | `6000` (`DEFAULT_BASELINE_MAX_BYTES`) | `AI_MEMORY_PROFILE__BASELINE_MAX_BYTES` | Digest budget for a project with no pages yet, clamped to 2000 through 20000. |
| `apply_max_lines` | `40` (`DEFAULT_APPLY_MAX_LINES`) | `AI_MEMORY_PROFILE__APPLY_MAX_LINES` | Most lines `ai-memory profile apply` writes into a rules file. |
| `max_output_tokens` | `2000` (`DEFAULT_MAX_OUTPUT_TOKENS`) | `AI_MEMORY_PROFILE__MAX_OUTPUT_TOKENS` | Output-token allowance for one profile LLM call (classification and merge). Raise it when the provider spends part of the budget before the structured JSON, e.g. a thinking model, and the call fails with `finish_reason=length`. A truncated classification is halved and retried, so a large enough budget saves those extra calls. |
| `llm` | `true` | `AI_MEMORY_PROFILE__LLM` | Use the configured LLM provider for the profile when there is one. An [`[llm.profile]`](#llmtask) table gives the classify and merge calls their own provider and model. |
| `harvest_prompts` | `all` | `AI_MEMORY_PROFILE__HARVEST_PROMPTS` | `all` harvests every session's prompts; `interactive` skips prompts from sessions a launcher stamped as automation (an orchestrator sets `AI_MEMORY_SESSION_ORIGIN=automation`; the OpenCode plugins and the OMP extension mark a subagent's session themselves), so a generated brief is not harvested as the operator's own preference. Capture, handoff and recall are unaffected. |

## `[sanitize]`

Defined by `SanitizeConfig` in `ai-memory-core`. Built-in redaction patterns always run. They match known credential formats, so these are stored as written: a bare hex string, a password mentioned in prose, an unquoted all-letter `passphrase`, `pwd` or `--password` value, an all-letter `.netrc` password in an entry without `login`, under `default` or for a host name without a dot, an npm `_auth` or Docker `"auth"` value with an empty or non-ASCII user name, a password joined to a short flag (`mysql -pVALUE`), and an entry under `data:` in a Kubernetes Secret whose key is not a password-like name. Add an `extra_patterns` entry for a format of your own. The same patterns, `extra_patterns` and `allowlist` included, run over the path of a new page: a write that creates a page at a path they match is refused, and a page already stored at such a path can still be updated, restored, deleted and moved. A path is a name, so a match there counts only where a token starts (`claim_handoff_…` does not match the `aim_` key rule), a lowercase word after a token prefix (`sk-learn-…`) is a name, and the rules for credential directories (`.ssh`, `.aws`) do not apply. A name that still looks like a key, with digits or capitals after a prefix such as `aim_` or `sk-` at the start of a word, is refused for a direct write and renamed by consolidation and bootstrap, which replace the segment with `redacted-` and a digest of the page's directory, title and body instead of failing the batch. An `allowlist` entry the name contains exempts it.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `extra_patterns` | `[]` | `AI_MEMORY_SANITIZE__EXTRA_PATTERNS` | Additional regex patterns to redact. An invalid regex aborts startup. |
| `allowlist` | `[]` | `AI_MEMORY_SANITIZE__ALLOWLIST` | Substrings that are never redacted, even when a pattern matches them. Blank entries are dropped. To keep reviewed text in one page only, use [`write-page --allow-text`](usage.md#keeping-reviewed-text-from-redaction-for-one-write). |

## `[ingest]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `drop_tool_use_id_prefixes` | `[]` | `AI_MEMORY_INGEST__DROP_TOOL_USE_ID_PREFIXES` | Drop a tool event whose `tool_use_id` starts with one of these. |
| `drop_tool_names` | `[]` | `AI_MEMORY_INGEST__DROP_TOOL_NAMES` | Drop a tool event whose tool name equals one of these exactly. |
| `drop_events` | `[]` | `AI_MEMORY_INGEST__DROP_EVENTS` | Drop whole hook event kinds. `session-start` and `session-end` are rejected at load. |
| `record_tool_names` | `false` | `AI_MEMORY_INGEST__RECORD_TOOL_NAMES` | Name each tool call in its observation (`tool non-file: Bash`, plus a Claude Code skill or subagent type) instead of only its family. Never a tool's arguments. |
| `index_file_paths` | `false` | `AI_MEMORY_INGEST__INDEX_FILE_PATHS` | Store the checkout-relative path of the one file a kept file-tool call named (native hook client and generated TypeScript integrations), and count in `file_path_*` why the others got none ([design](design-file-path-index.md)). |

## `[hook_spool]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `max_attempts` | `8` (`DEFAULT_HOOK_SPOOL_MAX_ATTEMPTS`) | `AI_MEMORY_HOOK_SPOOL_MAX_ATTEMPTS` | Failed drain passes before a spooled hook event is dropped. 0 disables the limit. |

## `[capture]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `antigravity_transcript_roots` | `[]` | `AI_MEMORY_ANTIGRAVITY_TRANSCRIPT_ROOTS` | Additional operator-owned root directories where Antigravity hooks may read `<root>/<conversationId>/.system_generated/logs/transcript.jsonl` or `transcript_full.jsonl` (for Antigravity ACP agents outside `~/.gemini/<app>/brain`). Each entry must be absolute (or `~`-prefixed), contain no `.` or `..` components, and canonicalize to a real directory; at most 16 roots are checked. Env uses OS path-list separation (`:` on Unix, `;` on Windows). Never read from `.ai-memory.toml` or hook payloads. |

## `[routing]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `mid_session` | `follow-cwd` | `AI_MEMORY_ROUTING__MID_SESSION` | Attribution of a mid-session event after the cwd moved: `follow-cwd` or `sticky`. |
| `brief_on_project_change` | `false` | `AI_MEMORY_ROUTING__BRIEF_ON_PROJECT_CHANGE` | Brief the agent with a project's pinned, `_rules/` and `_slots/` pages, once per project per session, when a mid-session event resolves through a marker to a project other than the session's own. |

## `[auto_scope]`

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `mode` | `per_actor` | `AI_MEMORY_AUTO_SCOPE__MODE` | Keying of the active-project pointer: `per_actor`, `per_session` or `single`. |
| `session_ttl_secs` | `3600` (`DEFAULT_PER_KEY_TTL`) | `AI_MEMORY_AUTO_SCOPE__SESSION_TTL_SECS` | Lifetime of a per-key entry in the `per_session` and `per_actor` modes. 0 uses the default. |
| `max_entries` | `4096` (`DEFAULT_MAX_ENTRIES`) | `AI_MEMORY_AUTO_SCOPE__MAX_ENTRIES` | Cap on the per-key map, evicting the oldest insertions first. |

## `[auth]`

Keys that `ai-memory init` writes or generates are marked in the Purpose column. Prefer the environment variables for secrets.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `bearer_token` | unset | `AI_MEMORY_AUTH_TOKEN` | Shared bearer token required on HTTP routes. Generate one with `ai-memory generate-auth-token`. A template placeholder (for example `REPLACE_WITH_OUTPUT_OF_GENERATE_AUTH_TOKEN`) is refused at startup. |
| `bearer_token_file` | unset | `AI_MEMORY_AUTH__BEARER_TOKEN_FILE` | Owner-only file holding the shared bearer token. Managed by `ai-memory init` and `ai-memory auth enable`, which set `auth-tokens/default`. |
| `new_projects_restricted` | `false` | `AI_MEMORY_AUTH__NEW_PROJECTS_RESTRICTED` | Create new projects as `restricted` instead of `open`. |
| `secure_cookie` | `false` | `AI_MEMORY_AUTH__SECURE_COOKIE` | Mark the browser session cookie `Secure`, for `/web` behind an HTTPS-terminating proxy. |
| `root_username` | unset | `AI_MEMORY_AUTH__ROOT_USERNAME` | Username attributed to writes authenticated by the bearer token. |
| `root_issuer` | unset | `AI_MEMORY_AUTH__ROOT_ISSUER` | OIDC issuer of the root operator behind a trusted proxy. Set together with `root_subject`. |
| `root_subject` | unset | `AI_MEMORY_AUTH__ROOT_SUBJECT` | OIDC subject of the root operator. Set together with `root_issuer`. |
| `root_email` | unset | `AI_MEMORY_AUTH__ROOT_EMAIL` | Email shown for the root user in the web UI and `/api/v1`. |
| `root_name` | unset | `AI_MEMORY_AUTH__ROOT_NAME` | Display name of the root user. Falls back to `root_username`. |
| `token_pepper` | unset | `AI_MEMORY_AUTH__TOKEN_PEPPER` | Per-server pepper for native API key hashes. Generated by `ai-memory init`. Do not change it after the first key is added. |
| `actor_proxy_bearer_token` | unset | `AI_MEMORY_AUTH__ACTOR_PROXY_BEARER_TOKEN` | Bearer token for a trusted authenticating proxy that names the real user in `X-Memory-Actor-*` headers. |
| `initial_root_password` | unset | `AI_MEMORY_AUTH__INITIAL_ROOT_PASSWORD` | One-shot root password consumed on greenfield bootstrap. Set it through the environment. |
| `recovery_token` | unset | `AI_MEMORY_AUTH__RECOVERY_TOKEN` | Break-glass secret for `POST /auth/recovery`. Set it through the environment. |
| `trusted_proxy_cidrs` | `[]` | `AI_MEMORY_AUTH__TRUSTED_PROXY_CIDRS` | CIDRs allowed to supply `X-Forwarded-For` for login rate limiting. |

## `[auth.oauth]`

OAuth sign-in for `/mcp`, read only by `serve --enable-oauth`. Write these keys with a dot inside `[auth]` (`oauth.issuer = "…"`), never under an `[auth.oauth]` header: `ai-memory init` appends `[auth]` keys at the end of the file, and a table after `[auth]` would capture them.

| Key | Default | Env equivalent | Purpose |
| --- | --- | --- | --- |
| `issuer` | unset | `AI_MEMORY_AUTH__OAUTH__ISSUER` | Public URL of this server for OAuth (`serve --enable-oauth`), including any base path. |
| `client_origins` | `[]` | `AI_MEMORY_AUTH__OAUTH__CLIENT_ORIGINS` | Origins whose client metadata documents may be fetched. Required with `--enable-oauth`. |
