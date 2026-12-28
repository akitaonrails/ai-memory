# LLM Providers

> Provider configuration for consolidation and embeddings. Moved verbatim from the README front page.

ai-memory runs without an LLM: hooks still capture sessions, search uses
FTS5 + declared entities + graph neighbors, and summaries fall back to
rule-based output. Add an LLM provider
when you want LLM consolidation (on PreCompact / PostCompaction, on demand via
`memory_consolidate`, or opt-in at session end with
`AI_MEMORY_CONSOLIDATE_ON_SESSION_END`), richer linting, and bootstrap.
Substantive session ends always write a rule-based summary page + handoff either
way. A session containing only `SessionStart` / `SessionEnd` boundaries is
closed without a page, handoff, or provider job. When that empty session had
accepted startup context, its session-bound handoff is returned to the open
pool for the next receiver instead of being lost.
PreCompact / PostCompaction write a rule-based checkpoint on the hook request.
Provider work for those checkpoints, and for opt-in SessionEnd, is durably
queued after those deterministic writes and handled by one bounded server
worker, so hook drain latency does not cancel it. The worker starts whenever a
consolidator is configured; SessionEnd enqueue stays behind the opt-in flag.
A checkpoint rewrite still queued when the session ends runs once anyway, even
with the flag off. One already running when the session ends finishes after the
SessionEnd summary and replaces it, so with the flag off the latest page can
leave out the end of the session; the summary stays reachable as the superseded
version. Every queued job runs as the session owner recorded at session start,
not anonymously. Failed jobs retry with backoff and survive a server restart. A resumed native session is ended again only after its
observation generation advances; the persisted generation watermark makes
duplicate SessionEnd delivery and system clock skew converge without repeated
provider work. The end watermark and automatic handoff commit atomically, and
an interrupted keyed replay finishes the wiki commit, queue insert, and key
completion without duplicating that handoff. On the next SessionStart, the
newest cwd-eligible automatic handoff wins; accepting it expires older eligible
automatic handoffs without consuming manual or sibling-directory work. A new
automatic handoff also expires prior open automatic handoffs from its exact
cwd, so repeated SessionEnds cannot accumulate there before a receiver starts.

To keep consolidation style project-specific, write
`_prompts/consolidation.md` in that project's wiki. Its body can express
preferences such as "prefer Portuguese titles" or "omit routine CI noise".
Automatic, single-page, and multi-page consolidation use the page; a manual
`memory_consolidate` call can pass `instructions` to override it once. ai-memory
sanitizes and caps the value at 2,000 characters, JSON-encodes it in the user
message, and treats it as untrusted advisory data. It cannot supply facts,
request tool use or disclosure, or override the consolidation schema and
faithfulness rules. TTL-expired preference pages are ignored. With no active
page or argument, no preference block is appended.

Recommended defaults:

| Provider | Default | Use when |
|---|---|---|
| `anthropic` | `claude-haiku-4-5` | Best default for consolidation quality and rule classification. |
| `anthropic-oauth` | `claude-sonnet-4-6` | Use a Claude Pro/Max subscription via `claude setup-token`, no API key. Currently refused by Anthropic for third-party apps (usually `429`); see below. |
| `openai` | `gpt-5.4-mini` | Cheaper and faster hosted option. |
| `openai-oauth` | `gpt-5.5` | ChatGPT Pro/Plus/Codex backend via `ai-memory auth login openai-oauth`; no Platform API key. |
| `codex` | `gpt-5.6-luna` | Reuse the Codex CLI-owned `auth.json`; access-token refresh remains owned by `codex app-server`. |
| `cursor` | `cursor-grok-4.6-high` | Cursor subscription via the logged-in `agent` CLI. Runs `agent --print --mode ask` (read-only). Does not pass `--yolo`. The default id is the one `agent --list-models` labels "Grok 4.6". |
| `copilot` | `gpt-5.5` | GitHub Copilot Chat backend via `ai-memory auth login copilot` or `COPILOT_GITHUB_TOKEN`; requires a Copilot subscription. |
| `gemini` | `gemini-3.5-flash` | Google-hosted option with a generous free tier. |
| `vertex` | `gemini-3.5-flash` | The same Gemini models through Vertex AI, billed to a Google Cloud project (Cloud credits apply). Uses `gcloud` Application Default Credentials; no API key. |
| `bedrock` | `global.openai.gpt-6-luna` | Any Bedrock chat model through the Converse API, billed to an AWS account (AWS credits apply). Uses a Bedrock API key in `AWS_BEARER_TOKEN_BEDROCK` and `AWS_REGION`; no AWS SDK. |
| `opencode` | `mimo-v2.6-flash` | OpenCode Go or Zen via `OPENCODE_API_KEY`. Go is the default endpoint; `AI_MEMORY_LLM_BASE_URL` selects Zen. Set `AI_MEMORY_LLM_MODEL` to an id the chosen endpoint serves. |
| `openai-compat` | no default | OpenRouter, Ollama, vLLM, LM Studio, and other compatible endpoints. |
| `openai-compat` + `AI_MEMORY_LLM_BASE_URL=https://openrouter.ai/api/v1` | no default (recommended: `anthropic/claude-haiku-4.5`) | Hosted access to a large model catalogue through one key. See [OpenRouter](#openrouter) below and the empirical comparison in [`llm-provider-comparison.md`](llm-provider-comparison.md). |

`openai-oauth` stores a refresh token in `<data_dir>/auth.json` and talks to
the ChatGPT/Codex Responses backend, not `api.openai.com`. For Docker quick
starts, run `ai-memory auth login openai-oauth` with the wrapper so the token
lands in the same `ai-memory-data` volume as the server.

`codex` is independent from `openai-oauth`: it never copies credentials into
ai-memory's data directory and never reads a refresh token or ID token. It
reads only `tokens.access_token` and `tokens.account_id` from
`$CODEX_HOME/auth.json`, or from the platform home's `.codex/auth.json` when
`CODEX_HOME` is unset or empty. Each request reloads the file. A first 401 may
trigger one serialized `codex app-server --stdio` recovery followed by one
retry; further 401 responses fail with a reauthentication hint. Override the
binary with `AI_MEMORY_CODEX_EXECUTABLE` when `codex` is not on `PATH`.

```bash
export AI_MEMORY_LLM_PROVIDER=codex
export AI_MEMORY_LLM_MODEL=gpt-5.6-luna
export AI_MEMORY_LLM_REASONING_EFFORT=medium
ai-memory llm-test --provider codex --model gpt-5.6-luna --prompt "Reply with OK"
ai-memory llm-test --provider codex --model gpt-5.6-luna --structured --prompt "Return a short answer"
```

`cursor` uses the Cursor Agent already logged in on this machine. Set
`AI_MEMORY_LLM_PROVIDER=cursor`. The default model is `cursor-grok-4.6-high`
("Grok 4.6" in `agent --list-models`); any other id from that list works.
`AI_MEMORY_CURSOR_AGENT` overrides the binary. The provider writes the prompt
into a temporary workspace and calls `agent --print --mode ask --trust`. It
does not pass `--yolo` or `--force`: consolidation text is untrusted captured
content, and those flags would allow tool execution. The Cursor CLI has no
JSON-schema mode, so the schema travels in the prompt. The answer is parsed
leniently (code fences and surrounding prose are stripped) and then
deserialised into the expected type; nothing checks it against the schema
itself, so a value that deserialises is accepted even if it breaks a constraint
serde does not enforce. The `agent` process does not inherit the server's
environment. It gets `PATH`, `HOME`, user and locale variables (`LANG`,
`LC_*`), temp and XDG directories, `DBUS_SESSION_BUS_ADDRESS`, proxy and CA
settings, the Windows process basics, and every `CURSOR_*` variable, so
`AI_MEMORY_AUTH_TOKEN` and other providers' keys never reach it. The per-call
workspace is created under the system temp directory captured at startup.

```bash
export AI_MEMORY_LLM_PROVIDER=cursor
export AI_MEMORY_LLM_MODEL=cursor-grok-4.6-high
ai-memory llm-test --provider cursor --model cursor-grok-4.6-high --prompt "Reply with OK"
```

`vertex` calls the same Gemini models as `gemini`, through Vertex AI instead of
AI Studio. Usage is billed to a Google Cloud project, so Google Cloud credits
(free trial, startup and promotional credits) pay for it; they do not pay for
AI Studio. There is no API key. The provider uses Google Application Default
Credentials, read from the same places Google's SDKs read them:

- `GOOGLE_APPLICATION_CREDENTIALS`, the path to a service-account key file;
- otherwise the file `gcloud auth application-default login` writes:
  `$CLOUDSDK_CONFIG/application_default_credentials.json`, else
  `~/.config/gcloud/` (`%APPDATA%\gcloud\` on Windows).

`GOOGLE_CLOUD_PROJECT` names the project to bill. Without it, ai-memory uses
the project the credentials file names (`project_id` in a service-account key,
`quota_project_id` in a `gcloud` login). `GOOGLE_CLOUD_LOCATION` picks the
region and defaults to `global`, which serves the newest Gemini models. The
access token is refreshed before it expires and re-read after a `401`, so a new
`gcloud` login is picked up without a restart. Workload identity federation,
service-account impersonation and the GCE metadata server are not supported.
The project needs the Vertex AI API enabled
(`gcloud services enable aiplatform.googleapis.com`), and the account needs the
`roles/aiplatform.user` role. Embeddings are unchanged: `vertex` covers the
chat provider only.

The Docker wrapper (`bin/ai-memory`, `bin/ai-memory.ps1`) forwards these four
variables to its helper container. It mounts only your home directory, so the
key file and the `gcloud` directory must live under it. On Windows, set
`CLOUDSDK_CONFIG` to `%APPDATA%\gcloud` when you use a `gcloud` login: the
Linux helper otherwise looks in `~/.config/gcloud/`.

```bash
gcloud auth application-default login
export GOOGLE_CLOUD_PROJECT=my-project
export AI_MEMORY_LLM_PROVIDER=vertex
ai-memory llm-test --provider vertex --model gemini-3.5-flash --prompt "Reply with OK"
```

`bedrock` calls Amazon Bedrock's
[Converse API](https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Converse.html)
on `bedrock-runtime`, the one request shape that works for every chat model
Bedrock serves. Usage is billed to the AWS account the key belongs to, so AWS
credits pay for it. It authenticates with a
[Bedrock API key](https://docs.aws.amazon.com/bedrock/latest/userguide/api-keys.html)
in `AWS_BEARER_TOKEN_BEDROCK`, the variable the AWS SDKs read, sent as
`Authorization: Bearer`. Access keys, profiles and SigV4 signing are not
supported. A short-term key lasts at most 12 hours and works only in the
region it was created in. A long-term key lasts until the expiry you set.
API keys are available only in
[some regions](https://docs.aws.amazon.com/bedrock/latest/userguide/api-keys-supported.html).

- `AWS_REGION`, else `AWS_DEFAULT_REGION`, picks the host,
  `https://bedrock-runtime.<region>.amazonaws.com`. There is no default
  region: the build fails with a message naming `AWS_REGION`.
- `AI_MEMORY_LLM_BASE_URL` (`llm_base_url`) replaces that host, for a FIPS
  endpoint (`https://bedrock-runtime-fips.us-east-1.amazonaws.com`) or a VPC
  interface endpoint.
- `AI_MEMORY_LLM_MODEL` defaults to `global.openai.gpt-6-luna`, GPT-6 Luna
  through its global cross-region inference profile: OpenAI's low-cost model
  for high-volume work, callable from every commercial region. GovCloud has no
  global profile, so set a `us-gov.` model there. Any model id
  (`amazon.nova-lite-v1:0`), inference profile
  (`global.anthropic.claude-haiku-5-5`, `us.…`, `eu.…`) or inference-profile ARN
  that serves Converse works instead. The
  [model card](https://docs.aws.amazon.com/bedrock/latest/userguide/model-cards.html)
  lists each model's ids and APIs. The IAM identity behind the key needs
  `bedrock:InvokeModel` on the profile, and, for the OpenAI models, on the
  account's default project (`arn:aws:bedrock:<region>:<account>:project/default`).

Structured output uses a single `result` tool. Claude and Nova get
`toolChoice` forced onto it. Converse rejects a forced choice from every other
model, so those models keep `auto` and may answer with the JSON as text, which
is parsed the same way. Claude models that reject a non-default `temperature`
or a forced tool on the Anthropic API get the same treatment here.
`AI_MEMORY_LLM_REASONING_EFFORT` is not sent, nor is a task's or fallback
entry's `reasoning_effort`, and embeddings are unchanged: `bedrock` covers the
chat provider only. In `[[llm_fallbacks]]`, `bedrock`
takes its key from `api_key_env` like `anthropic`, and its host from
`base_url`, else the region.

```bash
export AWS_BEARER_TOKEN_BEDROCK=...        # Bedrock console > API keys
export AWS_REGION=us-east-1
export AI_MEMORY_LLM_PROVIDER=bedrock
ai-memory llm-test --provider bedrock --model global.openai.gpt-6-luna --prompt "Reply with OK"
```

Both `gemini` and `vertex` honour `AI_MEMORY_LLM_REASONING_EFFORT`
(`llm_reasoning_effort`): Gemini 3 and Gemini 4 models map it to
`generationConfig.thinkingConfig.thinkingLevel` (clamped to each model's
published levels: `LOW`/`MEDIUM`/`HIGH`/`XHIGH` on `gemini-4-neon` and
`gemini-4-hydrogen`, `LOW`/`MEDIUM`/`HIGH` on `gemini-4-carbon`,
`gemini-4-argon`, `gemini-3.8-flash`, `gemini-3.7-flash` and `gemini-3.1-pro`,
`MINIMAL`/`LOW`/`MEDIUM`/`HIGH` on `gemini-3-flash`, `gemini-3.1-flash-lite`,
`gemini-3.5-flash`, `gemini-3.5-flash-lite` and `gemini-3.6-flash`, and
`LOW`/`HIGH` on `gemini-3-pro`), while Gemini 2.5 models map it to
`thinkingBudget` (`0` for `none` on 2.5 Flash / Flash-Lite, `1024` for
`minimal`/`low` and `none` on 2.5 Pro, `8192` for `medium`, `24576` for `high`
and above). Leaving `llm_reasoning_effort` unset preserves the existing
defaults: `thinkingBudget: 0` on `gemini-2.5-flash` (including `-lite`),
`gemini-3.5-flash` (non-lite) and `gemini-3.8-flash` (non-lite), and omitted
elsewhere so the model's own default applies. Set `llm_reasoning_effort = "low"`
when running `gemini-4-hydrogen` or `gemini-4-neon` for consolidation or
auto-improve so they do not spend their default `HIGH` thinking budget on every
call. To lower it for one task only, set `reasoning_effort` in that task's
`[llm.<task>]` profile instead (see
[per-task reasoning effort](llm-provider-fallback.md#per-task-reasoning-effort)). Thinking tokens count toward `maxOutputTokens`, so raising the effort on
structured workloads may require a larger output budget.

Codex credential storage mode `file` is supported. `auto` works only when its
effective credential is present in `auth.json`; keyring-only and ephemeral
credentials are not read and produce an actionable missing-auth-file error.
Docker is not configured automatically: the Codex executable, `CODEX_HOME`,
and its credential file must all exist in the same container/environment as
ai-memory.

`opencode` talks to OpenCode's gateway with the `sk-...` key from
`opencode.ai/auth`, read from `OPENCODE_API_KEY` only; it does not fall back
to `LLM_API_KEY`. It defaults to the **Go** endpoint,
`https://opencode.ai/zen/go/v1`: a subscription with a per-model monthly
allowance rather than per-token billing. Set
`AI_MEMORY_LLM_BASE_URL=https://opencode.ai/zen/v1` (or `llm_base_url` in
`config.toml`) for **Zen**'s pay-per-token catalogue. Model ids are per
catalogue and written plainly (`mimo-v2.5`, `glm-5.3-flash`), not in the
`opencode-go/<model>` form OpenCode's own client config uses. The built-in
default is `mimo-v2.6-flash`, served by Go. When selecting Zen, set
`AI_MEMORY_LLM_MODEL` to a model from its catalogue, such as `claude-sonnet-5-5`.
The provider preserves the chosen catalogue and does not switch billing products
automatically. Published Responses models, including `gpt-5.6-luna` and
`gpt-6-luna`, use `/responses`. The wire API follows the selected catalogue:
`minimax-m3`, `minimax-m2.7`, and `qwen3.8-max` use `/messages` on Go and
Chat Completions on Zen. Go's `muse-spark-1.3-contributor` and
`muse-spark-1.2-contributor` use `/responses`. Supported Claude and the other
mapped Qwen models use `/messages`; remaining models retain Chat Completions.
Changing the base URL reselects the transport and preserves timeout, reasoning
effort, and operator headers. Go is identified by a URL path ending in
`/zen/go` or `/zen/go/v1`, optionally including a complete endpoint;
custom proxy URLs with other paths use the Zen mapping.
See the official [Go endpoints](https://opencode.ai/docs/go/#endpoints) and
[Zen endpoints](https://opencode.ai/docs/zen/#endpoints), whose source tables
are [go.mdx](https://github.com/anomalyco/opencode/blob/dev/packages/web/src/content/docs/go.mdx)
and [zen.mdx](https://github.com/anomalyco/opencode/blob/dev/packages/web/src/content/docs/zen.mdx).
The provider sends the
`x-opencode-session` correlation header OpenCode asks for, one id per logical
operation, and its own `User-Agent`; `AI_MEMORY_LLM_HEADERS` overrides
either. `AI_MEMORY_LLM_REASONING_EFFORT` and `AI_MEMORY_LLM_TIMEOUT_SECS`
apply as for every other provider. `AI_MEMORY_LLM_PROVIDER` / `llm_provider`
also accept the historical aliases `opencode-zen` and `opencode_zen` for the
same provider (`llm-test --provider` takes only `opencode`); the endpoint is
chosen by the base URL, not the alias.

```bash
export AI_MEMORY_LLM_PROVIDER=opencode
export AI_MEMORY_LLM_MODEL=mimo-v2.6-flash
ai-memory llm-test --provider opencode --model mimo-v2.6-flash --prompt "Reply with OK"
```

For Claude through Zen:

```bash
export AI_MEMORY_LLM_PROVIDER=opencode
export AI_MEMORY_LLM_BASE_URL=https://opencode.ai/zen/v1
export AI_MEMORY_LLM_MODEL=claude-sonnet-5-5
ai-memory llm-test --provider opencode --model claude-sonnet-5-5 --prompt "Reply with OK"
```

<a id="openrouter"></a>
[OpenRouter](https://openrouter.ai) is used through the generic `openai-compat`
provider, the same wiring as Ollama, vLLM, and LM Studio. There is no dedicated `openrouter` provider name, and setting
`AI_MEMORY_LLM_PROVIDER=openrouter` fails at startup with
`AI_MEMORY_LLM_PROVIDER=openrouter is not one of anthropic|openai|gemini|openai-compat|...`.
Select it by pointing the compat base URL at OpenRouter and supplying its
`sk-or-v1-...` key through `LLM_API_KEY`:

A minimal working env-file (drop into `~/.config/ai-memory/openrouter.env`
or the Docker `--env-file` argument):

```env
LLM_API_KEY=sk-or-v1-...

AI_MEMORY_LLM_PROVIDER=openai-compat
AI_MEMORY_LLM_BASE_URL=https://openrouter.ai/api/v1
AI_MEMORY_LLM_MODEL=deepseek/deepseek-v4-flash
AI_MEMORY_LLM_COMPAT_STRICT=true
# Set only when the endpoint defaults an omitted field to SSE:
AI_MEMORY_LLM_COMPAT_STREAM=false
```

Then verify:

```bash
ai-memory llm-test --provider openai-compat \
    --model deepseek/deepseek-v4-flash --prompt "Reply with OK"
```

`AI_MEMORY_LLM_COMPAT_STRICT=true` sends OpenAI-style
`response_format=json_schema` for every structured call. Modern hosted
gateways honour it; some model backends (DeepSeek among them) otherwise wrap
their JSON output in markdown fences that ai-memory's tolerant parser has to
strip, which occasionally drops a field. Setting it to `true` at the
env-file level is safer for consolidation reliability. Turn it off
(`AI_MEMORY_LLM_COMPAT_STRICT=false`) only for a specific model backend that
explicitly rejects the schema-constrained shape.

`AI_MEMORY_LLM_COMPAT_STREAM` controls the `stream` field on
`openai-compat` Chat Completions requests. Leave it unset to omit the field,
preserving the existing request shape. Set it to `false` when an endpoint
defaults an omitted field to Server-Sent Events. Setting it to `true` is
rejected before any request because this transport expects one JSON response
and does not decode SSE. Use `false` or leave the setting unset.

The `docker/.env.production.example` file in the repo ships with an OpenRouter
setup pre-filled, with `moonshotai/kimi-k2.6` as the sample model (see the
gotchas below for why reasoning models are ineligible). Model ids follow
OpenRouter's `provider/model` convention. There is no built-in default:
`AI_MEMORY_LLM_MODEL` is required, as it is for every `openai-compat` endpoint.

### Choosing a model

For LLM selection guidance, see
[`llm-provider-comparison.md`](llm-provider-comparison.md), where the project
keeps its own A/B tests of consolidation quality, latency, and cost. That comparison uses English consolidation fixtures and covers the
recommended default (`anthropic/claude-haiku-4.5`), the cheaper alternative
(`openai/gpt-5.4-mini`), and the reasoning-model ineligibility note; the
OpenRouter subsection here defers to it rather than duplicating rankings.

For workloads dominated by non-English content, community reports suggest
that a higher-recall multilingual embedder (for example `baai/bge-m3` via
the `openai-compat` embedder) noticeably improves retrieval quality
relative to the built-in English-only local embedder. Configuration is in
the embedding paragraph below.

ai-memory automatically layers OpenRouter's app-attribution headers
(`HTTP-Referer` and `X-Title`) whenever the base URL points at
`openrouter.ai`, so ai-memory traffic is credited on OpenRouter's app
leaderboard. `AI_MEMORY_LLM_HEADERS=HTTP-Referer=https://example.com,X-Title=my-app`
overrides them per operator. `AI_MEMORY_LLM_REASONING_EFFORT` is honoured on
this path: OpenRouter hosts receive `reasoning: { effort, exclude: true }`.

OpenRouter's LLM/completions API is what ai-memory uses above. It does **not**
reliably expose an OpenAI-compatible `/v1/embeddings` endpoint (historically it
has not), so do not assume an OpenRouter base URL works for the embedder. If a
given deployment of OpenRouter does offer an embeddings endpoint, verify it
answers the standard `/v1/embeddings` shape (`curl` the endpoint directly)
before relying on it. When it does, configure the embedder through the
openai-compat path rather than the openai path, which has an OpenAI-specific
key precedence chain:

```bash
export AI_MEMORY_EMBEDDING_PROVIDER=openai-compat
export AI_MEMORY_EMBEDDING_BASE_URL=https://openrouter.ai/api/v1
export AI_MEMORY_EMBEDDING_MODEL=baai/bge-m3
export AI_MEMORY_EMBEDDING_DIM=1024
# LLM_API_KEY is reused automatically when EMBEDDING_API_KEY is unset on
# the openai-compat embedder path; no second key is required.
```

`AI_MEMORY_EMBEDDING_DIM` is mandatory for openai-compat embeddings and must
match the model. The built-in local sentence-transformer
(`AI_MEMORY_EMBEDDING_PROVIDER=local`, see [`local-embeddings.md`](local-embeddings.md))
avoids hosted egress (`all-MiniLM-L6-v2` by default, `bge-small-en-v1.5` for
higher-recall English, or `multilingual-e5-small` for non-English wikis); for
larger multilingual vectors, serve `baai/bge-m3`, `intfloat/multilingual-e5-large`,
or similar on any provider that exposes a real `/v1/embeddings` endpoint.
The two endpoints are still independent, so setting `AI_MEMORY_LLM_BASE_URL`
alone does not redirect embeddings; set `AI_MEMORY_EMBEDDING_BASE_URL` too.

> [!TIP]
> **`openai-compat` sends `X-Request-Id` on every chat attempt.** Each HTTP
> attempt of one logical operation, including the strict-to-tolerant
> fallback, carries the same operation id (a 36-character UUID v7) in the
> `X-Request-Id` header, so a gateway that records it (for example as
> `req=<id>`) can correlate every attempt of the same operation and forward
> it to the engine (vLLM). The caller of the operation (the consolidation
> invocation or the auto-improve review) generates the id fresh, and it
> is never the agent's session id, so a gateway never sees two operations
> of one session, or a crash-resumed run, as one. Crash re-entry is exactly
> one new operation: a process restart or a queue re-claim mints a new id
> for the calls it makes. The official `openai` provider and `opencode` do
> not send this header; `opencode` keeps its own `x-opencode-session`
> contract. Because ai-memory owns the header on the `openai-compat` path, a
> static `x-request-id` entry in `AI_MEMORY_LLM_HEADERS` is refused at
> startup for that provider; the dynamic value must not be shadowed or
> duplicated.

> [!TIP]
> **`openai-compat` can also say what each operation is.** With
> `AI_MEMORY_LLM_REQUEST_METADATA_HEADERS=true` (`llm_request_metadata_headers
> = true`), every chat attempt carries, next to `X-Request-Id`:
>
> | Header | Value | Sent when |
> | --- | --- | --- |
> | `x-ai-memory-workload` | `consolidation`, `profile`, `dream`, `lint`, `auto-improve`, `experience`, `bootstrap`, `query-answer`, `rerank` or `unspecified` | always |
> | `x-ai-memory-workspace` | workspace name | the operation reads one workspace |
> | `x-ai-memory-project` | project name | the operation reads one project |
> | `x-ai-memory-user` | username | the operation acts for one user |
>
> A gateway can use them to attribute cost or apply a limit per workload,
> project or user. A header the operation cannot name with one value is left
> out, never guessed: a profile classification batch mixing several
> operators' sentences sends no user, a `memory_query` answer (whose
> evidence spans projects) sends no scope, and the rerank call sends only the
> workload. A value that is not a valid HTTP header value (a non-ASCII
> project name, for example) is also left out. The values are identifiers,
> never page content. The setting is off by default, only `openai-compat`
> sends these headers (the official providers, `opencode`, and a fallback to
> another provider never do), and the four names are refused in
> `AI_MEMORY_LLM_HEADERS` for `openai-compat` whether or not the setting is
> on. The setting is server-wide: an `openai-compat` entry in
> `llm_fallbacks` sends the headers to its own endpoint too, so turn it on
> only when every `openai-compat` endpoint you configure may see your
> workspace, project and user names.

### Gateways whose token rotates

`LLM_API_KEY` is read once at startup, so a gateway whose bearer token is
rewritten in a file (by a login CLI or a secrets agent) needs a restart after
every rotation. Point `llm_api_key_file` (`AI_MEMORY_LLM_API_KEY_FILE`) at the
file instead:

```toml
llm_provider = "openai-compat"
llm_base_url = "https://gateway.example.com/v1"
llm_model = "your-model"
llm_api_key_file = "/path/to/api-key"
```

The key is cached after the first read. On a `401` the file is read again, and
the request is retried once only if the key changed; a file still holding the
rejected key returns the `401` without a second request.

### Falling back when credit or quota runs out

An ordered `[[llm_fallbacks]]` chain moves to the next provider on a transient
failure and also when a provider says the account is out of credit, quota or
billing: Anthropic's `400` "credit balance is too low", OpenAI's
`429 insufficient_quota`, an OpenRouter `402`, a Gemini daily
`RESOURCE_EXHAUSTED`, a Codex `usage_limit_reached` or a Copilot
`quota_exceeded`. A plain invalid-key `401` does not fall back. The exhausted
provider is skipped for `llm_quota_cooldown_secs` (default 900). The next
call after that tries it again, so it takes over again once topped up.

```toml
llm_provider = "anthropic"
llm_model = "claude-sonnet-4-6"

[[llm_fallbacks]]
provider = "openai"
model = "gpt-5.4-mini"
api_key_env = "OPENAI_API_KEY"
```

`ai-memory status` then shows `primary anthropic/claude-sonnet-4-6 exhausted
(credit/quota); using fallback openai/gpt-5.4-mini`. The full rule, with the
per-provider signals, is in
[`llm-provider-fallback.md`](llm-provider-fallback.md#credit-and-quota-exhaustion).

### Probing the server's own provider

`ai-memory llm-test` builds a provider from the shell it runs in. That is the
right check before a key goes into the config, and it works with the server
down — but it is the wrong check when the server runs in a container or on
another host, because the keys exist there and not in your shell. A failure
like `building LLM provider` (no key) or a provider `400 Please pass a valid
API key` says nothing about the server in that case.

`ai-memory llm-test --server` asks the server to run the probe itself, with its
own configured provider, fallback chain and keys, and prints the provider,
model, latency and the error class:

```bash
ai-memory llm-test --server
```

It is the same probe `status` and the health panel name when a provider call
fails, it runs one fixed short prompt, and it takes no `--provider`, `--model`,
`--prompt`, `--base-url` or `--api-key`: a client cannot hand the server a key
nor point it at another URL. On a multi-user server the route is root-only, and
a provider's error body is scrubbed before it is printed, so a key the provider
quoted back never reaches your terminal. Without a configured provider the
server answers `503` and says so.

### Security and gotchas

- **Bind address vs. port publish.** When running inside a container, the
  process-level bind (`--bind 0.0.0.0:49374` or similar) does not decide
  who can reach the port; the container's publish spec does. `-p 127.0.0.1:49374:49374` restricts to loopback on the host;
  `-p 49374:49374` publishes on every host interface. If the port is
  ever reachable beyond loopback, generate a bearer token first:
  ```bash
  ai-memory generate-auth-token
  export AI_MEMORY_AUTH_TOKEN=<token>
  export AI_MEMORY_ALLOWED_HOSTS=<host,host,...>
  ```
  The server logs a loud startup warning about non-loopback exposure
  without a token; treat it as blocking. `AI_MEMORY_ALLOWED_HOSTS`
  guards against DNS-rebinding. TLS termination is expected to sit in
  front of the process; see [`docs/https-via-proxy.md`](https-via-proxy.md).
- **Secret hygiene.** The env file that holds `LLM_API_KEY` (and any
  provider-specific key you set) should be `chmod 600` and outside any
  directory a version-control tool sees. If you back up
  `~/.config/ai-memory/` (see [`docs/backup.md`](backup.md)), exclude
  the env file. The sample script and mirror `.gitignore` shipped
  there already exclude `*.env` by default.
- **Cheap models can drift.** LLM consolidation writes durable wiki
  pages, so a model that occasionally fabricates a `kind: decision`
  page for a session that made no decision leaves a page in the wiki
  that ai-memory will treat as first-class evidence on subsequent
  reads. This is a known cost of running a smaller / cheaper model on
  the consolidation prompt. Spot-check
  `<data_dir>/wiki/<workspace>/<project>/decisions/` during the first
  week on a new model for pages you do not recognize; if any appear,
  either raise the provider tier for consolidation only (keep the
  cheaper model for retrieval reranking) or unset
  `AI_MEMORY_LLM_PROVIDER` to fall back to the deterministic
  rule-based path.
- **`:free`-suffix models draw from a shared quota.** Any model id
  ending in `:free` on OpenRouter is served from a pool shared across
  all users of the free tier, not the caller's paid budget. When that
  pool is exhausted, requests fail with an upstream-shared-pool
  rate-limit error. They are fine for evaluation but unreliable for
  production; prefer a model listed with multiple upstream providers on its
  OpenRouter page.
- **Reasoning-mode models are ineligible for consolidation.**
  Consolidation and lint use a strict-JSON output contract; reasoning
  models route most of their token budget through internal reasoning
  and either stall past the 300 s per-request ceiling or return empty
  strings. `docs/install.md#llm-provider-tiers` has the standing "what
  we don't recommend" note listing the pattern; the same applies to
  any OpenRouter model flagged as a reasoning/thinking variant. Prefer
  a non-reasoning peer for `AI_MEMORY_LLM_MODEL`.

`anthropic-oauth` hits the same `/v1/messages` endpoint as `anthropic` but
authenticates with an OAuth bearer token instead of an API key. Run
`claude setup-token` once; it prints the token and does not save it anywhere, so
export it yourself as `ANTHROPIC_OAUTH_TOKEN=<token>` (or
`CLAUDE_CODE_OAUTH_TOKEN`) and set `AI_MEMORY_LLM_PROVIDER=anthropic-oauth`. No
`ANTHROPIC_API_KEY` is needed. The Docker
wrappers forward either token by name to short-lived helper commands such as
`llm-test`; configure the long-lived server container separately as shown in the
installation guide.

For both Anthropic providers, ai-memory omits `temperature` for Claude
4.7 and later models and Claude Mythos Preview because those models reject
non-default sampling parameters. `llm-test` sends the same representative 0.2
value as the normal pipeline before the provider applies that compatibility
rule.

`llm_temperature` (`AI_MEMORY_LLM_TEMPERATURE`) replaces those per-workload
values for every provider, `llm-test` included, when an endpoint accepts only
its default temperature. The Claude rule above still drops it.

**⚠️ Unofficial and against Anthropic's usage policies. Use at your own risk;
it may get your account rate-limited or banned. See
[the warning in `docs/install.md`](install.md#anthropic-via-claude-subscription-oauth).**

Anthropic currently refuses subscription tokens from third-party apps
([legal and compliance](https://code.claude.com/docs/en/legal-and-compliance)),
so expect `anthropic-oauth` to fail on every request, typically with
`provider error 429` and `rate_limit_error`, even though the same token works
in the `claude` CLI. That 429 is a policy refusal, not a real rate limit. Use
the `anthropic` provider with an Anthropic Console API key, or another provider
from the table above.

`copilot` stores a GitHub user token in the same auth file, exchanges it for a
short-lived Copilot API token via GitHub's `/copilot_internal/v2/token`, and
uses the Copilot Chat endpoint with `vscode-chat` integration headers. You can
also set `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, or `GITHUB_TOKEN` on the server.

Structured Copilot Chat Completions stopped at the token budget
(`finish_reason = "length"`) fail with `truncated-response`, even if the
returned text parses as JSON. This is a terminal failure; increase the output
budget or reduce the requested output before trying again. Plain text
completions keep returning the generated text.

> [!TIP]
> **For the OAuth/subscription backends, prefer a small, fast model** via
> `AI_MEMORY_LLM_MODEL` where the backend lets you choose one. ai-memory's LLM
> work (consolidation, lint, explore) is summarisation, not hard reasoning, so a
> Haiku/mini-class model is plenty and is much easier on subscription rate
> limits. Save the high-effort thinking models for your coding agent. Per backend:
> - `anthropic-oauth`: set `claude-haiku-4-5`.
> - `openai-oauth` / `codex`: leave the provider default (`gpt-5.5`). The
>   Codex/ChatGPT backend only accepts a small server-defined set of model ids
>   and rejects others (e.g. `gpt-5-mini`) with a deterministic 400, so do not
>   override the model here.
> - `copilot`: a mini-class id such as `gpt-5-mini` may work, but Copilot's
>   accepted model set is unverified. Check before relying on it, and fall back
>   to the default if the endpoint rejects your choice.

> [!TIP]
> **OpenAI-compatible structured output is schema-constrained by default.**
> ai-memory sends each operation's JSON Schema through
> `response_format=json_schema`, which recent Ollama, vLLM, LM Studio, and
> llama.cpp releases honour. It falls back to the tolerant parser when an
> endpoint explicitly rejects that field or returns a malformed shape. Set
> `AI_MEMORY_LLM_COMPAT_STRICT=false` only for an incompatible endpoint.

The tolerant parser removes `<think>`, `<thinking>`, `<analysis>` and
`<reasoning>` wrappers outside the JSON answer and unwraps Markdown fences.
Literal tags inside JSON strings remain intact, so summaries can quote prompt
templates or other tagged text. Anthropic's structured text replies use the
same parsing rules when the provider uses automatic tool choice.

> [!TIP]
> **Thinking-capable local engines (vLLM / SGLang serving Qwen3-class
> models).** Such engines spend the output budget on a reasoning pass before
> the structured payload and can truncate the JSON mid-object
> (`finish_reason = "length"`). Set
> `AI_MEMORY_LLM_COMPAT_DISABLE_THINKING=true` to send
> `chat_template_kwargs: {"enable_thinking": false}` on every openai-compat
> request so the engine spends the budget on the payload instead. The knob is
> opt-in, openai-compat only, and off by default: existing vLLM / Ollama /
> LM Studio setups are unchanged unless it is set, and every other provider
> ignores it. When the engine still truncates a structured response, or
> returns HTTP 2xx with an empty `message.content`, the call fails fast
> with the terminal errors `truncated-response` / `empty-content`. There is
> no retry and no second HTTP call, and the error text carries no response
> content.

For small-context local models, configure both consolidation limits. The input
target accounts for the complete rendered prompt, including bounded slot and
current-page context plus the structured-output schema; the output limit is
sent to the provider. Their sum must fit the model context window, with extra
headroom because provider tokenizers differ:

```toml
[consolidation]
max_input_tokens = 10000
max_output_tokens = 1000
```

The equivalent environment variables are
`AI_MEMORY_CONSOLIDATION__MAX_INPUT_TOKENS` and
`AI_MEMORY_CONSOLIDATION__MAX_OUTPUT_TOKENS`. Provider failures during an
automatic PreCompact/PostCompaction checkpoint fall back to the deterministic
rule-based page; admission, storage, and scope errors still fail closed. The
validated minimums are 8,350 input and 1,000 output tokens at the default
`input_token_safety_margin` of 0.8; a lower margin shrinks the character budget
and needs a proportionally larger input target. For long sessions whose
observations exceed `max_input_tokens`, set optional `chunk_input_tokens` (0
disables, else `>= 8,350` and `<= max_input_tokens`, or
`AI_MEMORY_CONSOLIDATION__CHUNK_INPUT_TOKENS`) to split chronological windows
into up to 8 chunks before merging the compiled session summary and extracted
wiki pages.

Every chat provider bounds each completion request at 300 seconds
(`AI_MEMORY_LLM_TIMEOUT_SECS` to override, or `llm_timeout_secs = 900` in
config.toml; the quick openai-oauth token refresh keeps the default ceiling).
The default tolerates a local engine cold-loading a large model; slow hosted
gateways whose long completions exceed the ceiling fail every request with
`http: error sending request`, so raise the value there instead of watching
consolidation exhaust its retries.

Reranking is optional and off by default. With an LLM provider configured,
`AI_MEMORY_RERANKER=llm` makes project and explicit-scope `memory_query`
calls over-fetch from the hybrid stage, fuse scopes, and make at most one LLM
call to reorder the best candidates. This can promote a relevant page that
RRF ranked below the requested cut, at the cost of LLM latency and usage. The
request sends the query plus at most 30 bounded page titles and search snippets
to the configured provider; all values are JSON-encoded and treated as
untrusted data. A timeout, provider error, or incomplete/invalid score set
preserves the normal order. The timeout is 20 seconds per query; raise it with
`AI_MEMORY_RERANK_TIMEOUT_SECS` (or `rerank_timeout_secs` in `config.toml`)
when a slow provider or a fallback chain needs longer to answer. To give the
reranker less work instead, lower `AI_MEMORY_RERANK_OVERFETCH` (or
`rerank_overfetch`): it scores that many candidates per requested hit, `3` by
default and `1` at the lowest, and the number of returned hits stays the same.
A smaller pool can miss a relevant page ranked further down. With `explain=true`,
`timings.rerank_candidates` reports how many were selected. `global=true` and supplemental global-preference
hits keep their existing non-RRF ranking. Concurrent LLM calls across the server
share `llm_max_concurrent` (`AI_MEMORY_LLM_MAX_CONCURRENT`, default `4`, bounded
`1..=64`); when `>= 2`, the scheduler reserves one foreground slot for `rerank`
and `query-answer` so background consolidation or lint cannot starve interactive
queries, and saturated `rerank` calls keep their local ranking without waiting.

By default the LLM reranker asks for one `{"candidate": n, "relevance": x}`
object per candidate. `rerank_llm_format = "array"` (or
`AI_MEMORY_RERANK_LLM_FORMAT=array`) asks instead for one number per candidate
in the order the candidates are numbered, `{"scores": [0.1, 0.9, 0.3]}`, which
has the model generate fewer tokens. The prompt, the `[0, 1]` scale and the
candidates sent stay the same. A value can only be matched to its candidate by
position, so a reply with too few or too many values, or any value outside
`[0, 1]`, is rejected whole and the query keeps the pre-rerank order. The
setting is opt-in while its quality is unmeasured: a well-formed array can still
put the candidates in the wrong order, so compare it on your own queries before
relying on it. The other rerankers ignore it and log a warning at startup.

`reranker = "decisions-choice"` (or `AI_MEMORY_RERANKER=decisions-choice`) sends one typed `POST /v1/decisions` request to OpenAI for each eligible query.
It requires `OPENAI_API_KEY` through the existing configuration auth resolver and an explicit `llm_model`; it needs no generative provider.
The request contains one Choice question over the candidate IDs, with the same query/title/snippet budgets and 30-candidate cap.
The request body is capped at 64 KiB and the response at 1 MiB.
The adapter shares the server's foreground LLM slots, and the rerank deadline includes time spent waiting for a slot.
Timeouts, refusals, HTTP errors and malformed probabilities keep the local order, without retries or redirects.
The key goes only to `https://api.openai.com:443`; `llm_base_url` may select an HTTP loopback IP origin for tests, which receives no Authorization header.
The client ignores inherited proxy settings so loopback traffic stays local.

Choice probabilities express relative competition within the candidate pool, not calibrated relevance.
Leave `min_relevance` unset globally, in project markers and on individual calls with this backend.
The existing filter behavior is unchanged; a fixed floor can remove different hits as the pool size changes.
For an external judge endpoint instead, see the [Jev adapter](jev-reranker-adapter.md).

To reach Decisions through a gateway, add a [`[rerank_endpoint]`](config-properties.md#rerank_endpoint) table with the gateway's full `url`, the `model` (or alias) to request and `api_key_env`, the name of the variable holding the gateway's credential.
The URL is used as written, path included, and must be `https`, or `http` to a loopback IP; `api_key_env` is required unless it is a loopback IP.
On this path only the named credential is sent, `OPENAI_API_KEY` and `llm_model` are not read, and a response naming a different model than the requested alias is accepted (gateways resolve aliases) and logged at debug level.
Without the table nothing changes: the key still goes only to `https://api.openai.com:443` and the response model must match `llm_model`.

`reranker = "gemini-decisions"` (or `AI_MEMORY_RERANKER=gemini-decisions`) sends one typed `POST /v1beta/decisions` request to the Gemini Developer API (`https://generativelanguage.googleapis.com:443`) using `gemini-decision-1` and `GEMINI_API_KEY` (or `GOOGLE_API_KEY`) in the `x-goog-api-key` header, without requiring a generative provider or reading `llm_model` / `llm_base_url`.
To send another model on this direct path, set [`gemini_decisions_model`](config-properties.md) (or `AI_MEMORY_GEMINI_DECISIONS_MODEL`), for example `gemini_decisions_model = "gemini-decision-2"`: Google serves [`gemini-decision-2`](https://aistudio.google.com/docs/models/gemini-decision-2) on the same endpoint and [request shape](https://aistudio.google.com/docs/decisions-api#request), at the [same price](https://blog.google/innovation-and-ai/models-and-research/gemini-models/gemini-decision-2/) per input token.
The value goes in the JSON `model` field and is checked at startup (1 to 128 ASCII letters, digits, `.`, `-` or `_`); the destination, credential and loopback rules do not change.
Google's [migration notes](https://aistudio.google.com/docs/decisions-api#calibration-migration) say the two models calibrate probabilities and confidence differently, so re-tune `min_relevance` on your own queries after switching.
Vertex AI does not expose the Decisions API; only the Gemini Developer API (`v1beta/decisions`) is supported directly.
Each eligible query sends one shared JSON-encoded input (`query` and 1-based numbered candidates with bounded titles and snippets, never internal page-version IDs) and up to 30 parallel 4-level `score` questions (`c1`..`cN`) evaluated in a single forward pass with zero output tokens.
Each returned expected score in `[0, 3]` is normalized to `[0, 1]` by dividing by `3.0`, producing calibrated per-candidate relevance scores compatible with `min_relevance`.
The adapter uses the same 64 KiB request cap, 1 MiB response cap, `rerank_timeout_secs`, foreground LLM slot, `rerank` workload telemetry (recording validated `usage.total_input_tokens` and `0` output tokens even when `prompt_feedback.block_reason` blocks the prompt or an answer is malformed), proxy bypass, no retry with the same key, and redirect refusal as Decisions Choice.
To reach Gemini Decisions through a gateway, add a [`[rerank_endpoint]`](config-properties.md#rerank_endpoint) table: the URL is used as written over `https` (or `http` to a loopback IP), and only the credential `api_key_env` names (plus any keys `gemini_decisions_api_key_envs` lists) is sent in `x-goog-api-key` (`GEMINI_API_KEY` and `GOOGLE_API_KEY` are never substituted).
On that path `rerank_endpoint.model` is sent, and a `gemini_decisions_model` left in the configuration is ignored with a startup warning.
To add API keys that take over a search when one is rate-limited, refused or failing, list their environment variables in [`gemini_decisions_api_key_envs`](config-properties.md#top-level-keys); they come after `GEMINI_API_KEY`/`GOOGLE_API_KEY` on the direct path, or after `rerank_endpoint.api_key_env` on a gateway, which must then be set.
Searches take turns: search *n* goes to live key *n*, wrapping around.
When a key answers `429`, reports exhausted quota (any status), is refused (`401`, `403`, or a `400` whose body names an invalid or expired key or `FAILED_PRECONDITION`, an unmet project prerequisite such as disabled billing) or fails with a `5xx` or a connection error, the same search moves to the next key until one answers, every live key has been tried, or `rerank_timeout_secs` runs out; that budget covers the whole search, not each attempt, and when it is spent the fused order stays.
The failed key sits out for the `Retry-After` header or Google `RetryInfo` delay, kept between 30 seconds and one hour, or for `llm_quota_cooldown_secs` (stretched by a longer hint) when it is out of quota or refused.
Any other `400` ends the search at once, because another key cannot fix a malformed request.
A key sitting out is skipped; when every key is, the search sends nothing and keeps the fused order. A single key is never set aside, so it behaves as it does without the list.
A search still takes one foreground slot and records one `rerank` workload call however many keys it tries; each key set aside is logged at WARN by position only (`key_position=0` is the primary key, `1` the first listed name), never by value.
Cooldowns live in memory and reset on restart.

`reranker = "rerank-api"` (or `AI_MEMORY_RERANKER=rerank-api`) sends one `POST` per eligible query to the URL `[rerank_endpoint]` names, in the shape Cohere's v2 rerank API documents: `{"model", "query", "documents", "top_n"}`, where each document is the bounded title and snippet and `top_n` is the pool size.
Jina, vLLM (`/rerank`, `/v1/rerank`, `/v2/rerank`) and OpenRouter (`/api/v1/rerank`) accept the same shape; Voyage's own API and Text Embeddings Inference's native `/rerank` use other field names, so reach them through a compatible gateway.
The response's `results[].index` and `results[].relevance_score` become the scores.
Cohere documents `relevance_score` as normalized to `[0, 1]`, so `min_relevance` works with it; a score outside that range (raw logits from a model served without its sigmoid activation), or a missing, duplicate or out-of-range index, fails the call and keeps the local order.
The table needs `url` and `model`; `api_key_env` is required unless the URL is a loopback IP, and no other provider's key is ever substituted.
The adapter uses the same request bounds, 1 MiB response cap, `rerank_timeout_secs`, foreground LLM slot, `rerank` workload telemetry, proxy bypass and redirect refusal as Decisions Choice.

`reranker = "local"` (alias `"hs-rerank-1"`, or `AI_MEMORY_RERANKER=local`) runs the MIT-licensed `hindsight-ai/hs-rerank-1` 114M multilingual ModernBERT cross-encoder (98M embedding table plus 15M 8-layer transformer across `en`, `es`, `fr`, `de`, `pt`, `ja`, `ko`, and `zh`, pinned to revision `6bc7caf42bfcd5873ed76309cd0785cb1f550f51`) in process on CPU via safe Candle. It needs no API key, generative provider, or data egress. When enabled, `ai-memory serve` fetches the ~250 MB bundle (`model.safetensors`, `tokenizer.json`, `config.json`) once into `<data_dir>/models/hs-rerank-1/` and verifies all three SHA-256 digests in memory before constructing the model; offline hosts can place the three pinned files there directly, while default `reranker = unset` downloads nothing. Each `(query, title + snippet)` pair uses the same byte budgets as `llm` (`1,000` / `200` / `600` bytes, capped at `1,024` tokens) and produces a calibrated `[0, 1]` sigmoid relevance score compatible with `min_relevance`, matching the upstream `CrossEncoder` reference to four decimal places (`0.9647` vs `0.0003`) at `123 ms` median for 10 candidates and `208 ms` median for 20 candidates on an AMD Ryzen 9 7950X3D CPU. Calls record in the `rerank` workload row and `recent_runs` ring even when no generative provider is configured.

**Measuring CPU contention.** The local reranker can score up to four
candidates in parallel, and Candle can also split each matrix multiplication
across CPU threads. On a many-core host the extra scheduling can slow down
short queries. Try starting the server with `RAYON_NUM_THREADS=4` in its
environment and compare it with the variable unset. Restart between runs,
warm up the model, then replay the same `memory_query` requests with the same
concurrency, `limit` and `rerank_overfetch`. Check the `rerank` row in
`ai-memory status --json` for latency and successful calls. Check for timeouts
before comparing runs, since a timed-out query keeps the original ranking.

Four is a starting point. This process-wide setting also affects other Rayon
work in the server. It leaves the candidate count unchanged and does not cap
total CPU use. Check the rest of your workload before keeping it.

To isolate model latency from search, run the following test from a source
checkout with and without the environment variable. It downloads the pinned
bundle on first use, checks the reference scores and prints timings for 10
and 20 candidates. To reuse the server's cache, set
`AI_MEMORY_TEST_RERANK_MODELS_DIR` to `<data_dir>/models`.

```sh
RAYON_NUM_THREADS=4 cargo test --release -p ai-memory-llm --lib \
  real_hs_rerank_1_matches_reference_scores_and_measures_cpu_latency \
  -- --ignored --nocapture
```

## Workload telemetry

`ai-memory status --json` (the root-protected `GET /admin/status` response)
includes `providers.llm_workloads` whenever a generative provider is configured or after a direct Decisions Choice, Gemini Decisions, `rerank-api` or local rerank call, alongside `providers.llm_scheduler` (slot capacity, in-flight foreground/background counts, saturation events) and the bounded 50-entry `providers.recent_runs` ring (also surfaced on `/web/health`).
Choice, Gemini Decisions, `rerank-api` and `reranker = "local"` record their calls in the existing `rerank` row even without a generative provider.
Validated reported usage remains counted when the answer is refused or invalid; an invalid model or usage envelope supplies no trusted token count.
The closed labels are `unspecified`, `consolidation`, `rerank`, `auto-improve`,
`bootstrap`, `query-answer`, `lint`, `profile`, `dream`, and `experience`.
Each row reports process-lifetime calls, successes and errors, total/max
latency, fixed-bucket p50/p95 upper bounds, last outcome, and token counts. The
counters are process-local and reset on restart; the server constructs the
configured provider wrapper once at startup and has no runtime provider reload.
`providers.llm_workloads_started_ms` gives the Unix time in milliseconds when
the counters started (null when no LLM provider is configured). A window is the
difference between two snapshots with the same `llm_workloads_started_ms`. A
restart, including one for a configuration change, starts a new value, so it
closes a segment, and a window spanning restarts adds its segments.

`estimated_input_tokens` and `estimated_output_tokens` use a deliberately
coarse four-characters-per-token estimate so structured and plain calls remain
comparable. `reported_input_tokens` and `reported_output_tokens` count only
responses for which the provider supplied usage; `usage_reported_calls` shows
that coverage. For structured output, the counters use the token counts on
the response that supplied the decoded JSON. An explicit zero counts as a
report. For OpenAI-compatible Chat Completions, a response with only
`prompt_tokens` or `completion_tokens` contributes that count. If both
are missing, the answer still works and only the estimates contribute,
as with text-only providers such as Cursor Agent.

The telemetry stores no prompt, completion, scope, project, or caller-supplied
label. A fallback chain is measured as one provider-interface invocation, not
as one call per internal candidate attempt; an outer caller retry is another
invocation. The workload label itself never selects a provider or model. A
task uses its own provider and fallback chain only when the config declares an
`[llm.<task>]` profile for it (see `config.default.toml`); every other task
uses the global provider and its fallback chain. `[[llm_fallbacks]]`,
`[llm.<task>]`, and `[[llm.<task>.fallbacks]]` also accept an optional `headers`
map layered case-insensitively over global `llm_headers` for gateway routing or
custom auth headers, and an optional `reasoning_effort` that replaces
`llm_reasoning_effort` for that task chain or candidate.

Embeddings are optional and separate from the LLM provider. Set
`AI_MEMORY_EMBEDDING_PROVIDER=openai`, `voyage`, `google`/`gemini`,
`openai-compat`, or `copilot` when you want vector retrieval in addition to
FTS5 + entity + graph-neighbor retrieval. `openai-compat` targets self-hosted
engines (Ollama, LM Studio, vLLM): it needs no API key and requires explicit
`AI_MEMORY_EMBEDDING_BASE_URL`, `AI_MEMORY_EMBEDDING_MODEL`, and
`AI_MEMORY_EMBEDDING_DIM`. The optional `EMBEDDING_API_KEY` credentials the
embedder alone and is checked before `OPENAI_API_KEY` and `LLM_API_KEY`, so
embeddings can run on a different provider than the LLM. Because the two
endpoints are independent, `AI_MEMORY_LLM_BASE_URL` redirects only the LLM;
set `AI_MEMORY_EMBEDDING_BASE_URL` as well or embedding traffic still goes to
the embedding provider's default endpoint. Both the FTS-only and
hybrid paths apply the same bounded page-authority adjustment after candidate
generation; embeddings improve relevance recall but do not decide which source
is canonical.

When a key runs out of credit or hits its rate limit, the embedder can move to
reserve keys for the same provider: list their environment variable names in
`embedding_fallback_api_key_envs`. The vectors keep the same
`{provider, model, dim}` identity, so nothing is re-embedded. See
[Embedding API key fallback](llm-provider-fallback.md#embedding-api-key-fallback).

Google retired `gemini-embedding-2-preview` on November 6, 2026 and routes its
requests to `gemini-embedding-2`, which it documents as the same embedding
space: "no other code changes or vector re-indexing are needed"
([model page](https://aistudio.google.com/docs/models/gemini-embedding-2-preview)).
Set `embedding_model = "gemini-embedding-2"`. On the next start the server
relabels vectors stored under the preview name, with the same provider and
dimension, to the new name in one transaction and logs how many it moved, so
nothing is re-embedded. A store that an older release already partly
re-embedded under the new name converges the same way. While the preview name
is still configured, startup logs a warning naming its replacement. Relabeling
only goes from a retired name to the successor Google documents; any other
model change still needs a re-embed.

Asymmetric embedding models, trained with a different instruction for
queries than for the text being indexed, need that instruction added to the
text itself; the OpenAI-compatible `/v1/embeddings` wire format has no field
for it. `AI_MEMORY_EMBEDDING_QUERY_PREFIX` and
`AI_MEMORY_EMBEDDING_DOCUMENT_PREFIX` (only applied by the `openai` and
`openai-compat` embedders) are prepended to query and document text
respectively, before the existing truncation, so a long body is still
truncated to the same overall input cap with the prefix included. Both are
empty by default (no behaviour change when unset) and are not trimmed, so
a publisher's trailing space is preserved exactly. For example, NVIDIA's
[`nvidia/Nemotron-3-Embed-1B-BF16`](https://huggingface.co/nvidia/Nemotron-3-Embed-1B-BF16)
(2048-dim, served locally through vLLM/`openai-compat`) specifies
`"query: "` for queries and `"passage: "` for documents per its model card:

```toml
embedding_provider = "openai-compat"
embedding_model = "nvidia/Nemotron-3-Embed-1B-BF16"
embedding_base_url = "http://localhost:8000/v1"
embedding_dim = 2048
embedding_query_prefix = "query: "
embedding_document_prefix = "passage: "
```

Base E5 models (`intfloat/e5-base-v2`, `e5-large-v2`, multilingual E5, …)
use the same `"query: "` / `"passage: "` convention. Instruction-tuned E5
variants and Qwen3-Embedding instead need a task-instruction string on the
**query side only** (their documents are embedded plain, with no document
prefix), and the two use **different exact spacing**, confirmed against
each model card:

- `intfloat/e5-mistral-7b-instruct`:
  `embedding_query_prefix = "Instruct: {task description}\nQuery: "`, with a
  trailing space after `Query:`.
- `Qwen/Qwen3-Embedding-0.6B` (and the other Qwen3-Embedding sizes):
  `embedding_query_prefix = "Instruct: {task description}\nQuery:"`, with **no**
  trailing space; the query text follows the colon directly.

Fill in your own task description for `{task description}`, leave
`embedding_document_prefix` unset for both, and don't copy one model's
exact string for the other. The trailing-space difference is
publisher-specified, not a typo.

Changing `embedding_query_prefix` alone never requires re-embedding: only
`embedding_document_prefix` is folded into the stored embedding identity
(a non-empty value changes what `ai-memory` treats as the current
`{provider, model, dim}` triple for that page's vectors), so a document
prefix change makes `memory_query` stop matching the old vectors and the
next `ai-memory embed` (scheduled or manual) pass re-embed them
automatically, without `--force`. `--force` remains useful to
re-embed everything immediately rather than waiting for scheduled
backfill, or to force a re-embed for a reason the triple alone doesn't
capture (e.g. touching up the vLLM server's tokenizer or quantization).

`AI_MEMORY_EMBEDDING_PROVIDER=copilot` reuses the same Copilot OAuth login as
the `copilot` LLM provider (`ai-memory auth login copilot` or
`COPILOT_GITHUB_TOKEN`/`GITHUB_COPILOT_API_TOKEN`), with no separate API key.
It defaults to model `text-embedding-3-small`, dim 1536, and calls Copilot's
`/embeddings` endpoint following the same OpenAI-compatible contract Copilot
documents for chat. That endpoint's exact shape is not covered by a live
test against Copilot here; treat it as needing a real-Copilot smoke test
before relying on it in production.

`AI_MEMORY_EMBEDDING_PROVIDER=local` needs no key and no server at all:
sentence embeddings run in-process (pure-Rust `all-MiniLM-L6-v2` by
default, `intfloat/multilingual-e5-small` / `multilingual-e5-small` for
non-English wikis, or `BAAI/bge-small-en-v1.5` / `bge-small-en-v1.5` for
higher-recall English; all 384-dim), with the model fetched once into
`<data_dir>/models/` under pinned checksums; see
[`docs/local-embeddings.md`](local-embeddings.md).

See [`docs/install.md#llm-provider-tiers`](install.md#llm-provider-tiers)
for env vars and Ollama and OpenRouter examples, and
[`docs/llm-provider-comparison.md`](llm-provider-comparison.md)
for the empirical model comparison.
