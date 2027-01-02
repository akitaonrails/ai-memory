# LLM provider fallback chains

Issue: #648

The top-level LLM provider can use an ordered fallback chain. Individual tasks
can also select their own provider and fallback chain.

## Task-specific providers

Configure an optional `[llm.<task>]` table for any of these tasks:
`consolidation`, `bootstrap`, `auto_improve`, `experience`, `dream`, `lint`,
`profile`, `rerank`, and `query_answer`. The `query_answer` provider handles
both `memory_query(answer=true)` and `memory_explore`. Scheduled lint is
rule-only unless `[maintenance] lint_llm_interval_secs` turns on the LLM pass,
which uses the `lint` provider.

```toml
[llm.bootstrap]
provider = "openai-compat"
model = "local-model"
base_url = "http://127.0.0.1:49375/v1"
api_key_env = "AI_MEMORY_LOCAL_ROUTER_TOKEN"

[[llm.bootstrap.fallbacks]]
provider = "gemini"
model = "gemini-3.5-flash"
api_key_env = "GEMINI_API_KEY"
```

The task's `provider` is required and nonblank. `model` defaults to that
provider's default model, except `openai-compat` requires both `model` and
`base_url`. A task never inherits the global endpoint. `api_key_env` names an
environment variable, not a credential value. Without it, the provider uses
its normal credential source. OpenAI OAuth, Codex and Cursor keep their
native login files or CLI and reject `api_key_env`. An explicitly named
variable that is missing fails `ai-memory serve` startup and never falls
back to the default provider's key.

When a task has no profile, it shares the same default provider instance and
fallback chain. A task profile replaces that chain with its own primary and
ordered fallbacks; global fallbacks are not appended. Task profiles work when
the global provider is unset, without enabling other tasks. Existing timeout
and compatibility settings apply globally, and so does
`llm_quota_cooldown_secs` (see
[Credit and quota exhaustion](#credit-and-quota-exhaustion)). `llm_headers`
also applies to every candidate, and a task primary or fallback can layer its
own `headers` on top (see [Per-candidate headers](#per-candidate-headers)).
Reasoning effort can differ per task and per candidate (see
[Per-task reasoning effort](#per-task-reasoning-effort)).

Scalar fields have nested environment forms, such as
`AI_MEMORY_LLM__BOOTSTRAP__PROVIDER`, `AI_MEMORY_LLM__BOOTSTRAP__MODEL` and
`AI_MEMORY_LLM__BOOTSTRAP__REASONING_EFFORT`.
Fallback lists are configured in `config.toml`, not through environment
variables. For each fallback's required fields, see
[`config-properties.md`](config-properties.md#llm_fallbacks).

### Per-task reasoning effort

`llm_reasoning_effort` applies to every chain unless something closer sets
`reasoning_effort`. A task profile's value applies to its primary and to each
of its fallbacks, and a fallback entry (global or task) can set its own value.
Each candidate sends the first value it finds: its own, then the task's, then
`llm_reasoning_effort`. A task without a profile keeps the default chain and
the global value. The values are those of `llm_reasoning_effort`, mapped to
each provider's own field; Bedrock, Copilot and Cursor send none.

This lets one task answer quickly while the others keep a deeper setting.
For example, with a model that thinks hard by default, interactive answers can
think less:

```toml
llm_provider = "openai"
llm_model = "gpt-5.5"
llm_reasoning_effort = "high"

[llm.query_answer]
provider = "openai"
model = "gpt-5.5"
reasoning_effort = "low"
```

`reasoning_effort` does not create a task profile. `provider` is still
required, so the profile repeats the provider settings, and the task chain
then holds only its own fallbacks, not the global ones. `none` is a value the
provider receives (it turns thinking off where the backend allows it), not
"unset": while `llm_reasoning_effort` is set, a task cannot fall back to the
model's own default.

## Original chain design

The following describes the original global fallback chain.

## Goals

- Fail over only after a transient provider failure, using the established
  `LlmError::is_transient()` policy, or after the provider reports that the
  account is out of credit, quota or billing (`LlmError::is_quota_exhausted()`).
- Preserve the original request, JSON schema, and logical operation id on every
  candidate attempt.
- Keep credentials in the existing one-time configuration load and out of logs,
  status payloads, and persisted state.
- Use the configured global request timeout for each candidate.
- Make the selected candidate and failover outcome observable through passive
  provider-health reporting.

## Non-goals

- A router for arbitrary third-party APIs or a Command Code integration.
- Reading credentials from another application's database or installing a
  provider CLI.
- Retrying deterministic failures such as authentication, invalid requests,
  unsupported schema, or malformed responses.
- Changing embeddings, hook latency, wiki/storage behavior, or MCP schemas in
  the first implementation. Embeddings later got reserve API keys for the same
  provider; see [Embedding API key fallback](#embedding-api-key-fallback).

## Configuration shape

The current top-level LLM fields remain the primary profile. Fallbacks live in
`config.toml` so a profile can carry an explicit base URL and a credential
*environment-variable name* without putting credential values in config.

```toml
llm_provider = "opencode"
llm_model = "mimo-v2.5-free"

[[llm_fallbacks]]
provider = "openai-compat"
model = "poolside/laguna-s-2.1-free"
base_url = "http://127.0.0.1:49375/v1"
api_key_env = "AI_MEMORY_LOCAL_ROUTER_TOKEN"

[[llm_fallbacks]]
provider = "gemini"
model = "gemini-3.5-flash"
api_key_env = "GEMINI_API_KEY"
```

`api_key_env` is optional when the provider already has a native credential
source, such as OpenAI OAuth or Copilot. The loader validates every profile and
resolves all credential material once. An invalid provider or malformed profile
fails every command at load. A key the entry does not recognise, such as a
misspelt `api_key_env`, is ignored and logged as a warning when a command
starts. A credential whose `api_key_env` variable is absent
fails `ai-memory serve` at startup, rather than leaving a latent fallback that
only fails under an outage, but does not stop other commands: `ai-memory
status` and the other thin clients never build the chain, so the variable only
has to be in the server's environment (for example a service wrapper's env
block), not exported in every shell.

The primary runs first, then the fallbacks in declaration order. Fallback
profiles have no environment-variable shorthand.

### Per-candidate headers

`llm_headers` goes to every candidate. A fallback entry, a task primary
(`[llm.<task>]`) and a task fallback can each set `headers`, a list in the same
`Name: Value` or `Name=Value` format, sent by that candidate only. The entry's
list is layered over `llm_headers`: a header named in both takes the entry's
value, and names compare case-insensitively, so exactly one value goes on the
wire. Entries without `headers` keep `llm_headers` unchanged. A list can add
or replace a header but cannot remove one: in a chain that also has an
`openai` fallback, an `anthropic-workspace-id` in `llm_headers` reaches that
fallback too. Keep provider-specific headers in `llm_headers` only when every
candidate accepts them.

This covers keys that need a different header value per key. An Anthropic key
that belongs to a workspace-scoped service account is refused without an
`anthropic-workspace-id` header, and a workspace id from another organization
is refused as not found, so one global value cannot serve two such keys:

```toml
llm_provider = "anthropic"
llm_model = "claude-haiku-4-5"
llm_headers = ["anthropic-workspace-id: wrkspc_PRIMARY"]

[[llm_fallbacks]]
provider = "anthropic"
model = "claude-haiku-4-5"
api_key_env = "SECOND_ANTHROPIC_KEY"
headers = ["anthropic-workspace-id: wrkspc_SECOND"]
```

Each list is validated at load like `llm_headers`, including the headers
ai-memory sets itself (`authorization`, `x-api-key`, `anthropic-version`, ...),
and an error names the list (`llm_fallbacks[0].headers entry 1`) without
echoing the entry. Values never appear in logs, status or health. Unlike
`llm_headers`, which can come from `AI_MEMORY_LLM_HEADERS`, these lists live
only in `config.toml`, so keep that file private if a value is a credential.
The NixOS module refuses them in `settings` for the same reason it refuses
`llm_headers`: that file lands in the world-readable Nix store.

## Implementation boundary

Add `FallbackLlmProvider` in `crates/ai-memory-llm/src/fallback.rs`:

```text
Config::load
  -> primary ProviderConfig + fallback ProviderConfig values
  -> build_provider for each value
  -> FallbackLlmProvider(Vec<Candidate>)
  -> existing Arc<dyn LlmProvider> consumers
```

Each `Candidate` records only a provider name and model for diagnostics plus its
`Arc<dyn LlmProvider>`. It does not retain raw configuration or credentials.
The wrapper implements all four trait entry points:

- `complete`
- `complete_with_operation_id`
- `complete_structured_raw`
- `complete_structured_raw_with_operation_id`

Each method calls the corresponding candidate method. A structured call passes
the unchanged schema to every eligible candidate; an operation-aware call passes
the same `LlmOperationId` to every eligible candidate. This keeps caller retry
and idempotency semantics intact.

`build_provider` remains the sole dialect/auth construction path. The CLI stays
thin: `Config::llm_provider_chain()` can return either `None`, one provider, or
the wrapper, while callers still receive `Option<Arc<dyn LlmProvider>>`.

## Failure policy and circuit state

| Failure | Try next candidate? | Rationale |
| --- | --- | --- |
| 429 | Yes | Existing transient policy. |
| 5xx | Yes | Existing transient policy. |
| timeout / connection error | Yes | Existing transient policy. |
| exhausted credit / quota / billing, disabled account (any status, see below) | Yes | The same request succeeds elsewhere; this provider fails until someone tops up or the quota resets. |
| 400 / 401 / 403 / 404 / 422 without a credit or quota signal | No | Usually request, capability, model, or credential configuration. |
| schema / response-shape / deserialize error | No | Same input would deterministically fail again. |

The same rule covers the credential exchanges in front of a provider: the
Copilot token exchange and the `openai-oauth`/OIDC refresh. A 429 or 5xx from
those token endpoints is transient, because the grant was not rejected; any
other non-2xx stays an auth failure with its re-login hint.

Before a candidate is called, the wrapper checks that chain entry's in-memory
circuit. Two entries with the same provider and model but different credentials
therefore rotate independently. A transient error opens only that entry's
circuit. The default cooldown is 30 seconds; a delta-seconds `Retry-After`
header or Google `RetryInfo.retryDelay` response detail extends it, clamped to
one hour. If overlapping requests fail, the circuit keeps the later deadline.
Other candidates remain eligible. A successful response closes that candidate's
circuit. Restarting the server clears circuits. The implementation
uses no durable circuit state and no separate forced request deadline.

If every eligible candidate fails, the wrapper returns a bounded aggregate
error containing provider/model labels and error classes, never response bodies
or secrets. A candidate skipped because its circuit is open appears as
`provider/model: skipped (circuit open: quota-exhausted)` (or `transient`), so
the error says why a candidate was not attempted.

When every candidate fails at the HTTP transport layer or remains in a circuit
opened by that failure, the durable SessionEnd queue uses the same bounded
outage backoff and passive recovery as for an unreachable direct provider.
That applies when every failure was a timeout after connecting, or when the
queue's outage pause is off; otherwise the queue
[pauses as a whole](#when-no-provider-can-answer).
The chain still returns immediately to callers that do not use the durable queue.

## Credit and quota exhaustion

When an account runs out of credit, the HTTP status alone looks like a
malformed request or a short rate limit: Anthropic sends
`400 invalid_request_error`, OpenAI `429 insufficient_quota` and OpenRouter
`402`. Only the `429` used to advance the chain, so an Anthropic primary with
an empty balance failed every consolidation and the configured fallback never
ran.

`LlmError::failover_class()` returns `Transient`, `QuotaExhausted` or
`Permanent`, and `is_transient()`, `is_quota_exhausted()` and
`should_fail_over()` all derive from it. The quota check lives in
`crates/ai-memory-llm/src/quota.rs`. It reads only the bounded error body that
`LlmError::Provider` already carries (at most 1 KiB, with secrets scrubbed),
returns a boolean, and logs no part of the body.

| Provider | Signal treated as `QuotaExhausted` |
| --- | --- |
| `anthropic`, `anthropic-oauth` | `credit balance is too low` (HTTP 400), `billing_error` (402), `reached your specified API usage limits` (monthly spend limit), `organization has been disabled` (403) |
| `openai` | `insufficient_quota` (429), `billing_hard_limit_reached`, `billing_not_active`, `account_deactivated` (401) |
| `openai-compat` (OpenRouter, DeepSeek and similar gateways) | any `402`; `insufficient credits`, `insufficient balance`, `out of credits`, `requires more credits`, `key limit exceeded` |
| `gemini` | `429 RESOURCE_EXHAUSTED` whose violated quota is a daily one (`PerDay`) or has `limit: 0`; `spending cap`; `credits are depleted` |
| `openai-oauth`, `codex` | `usage_limit_reached` / `usage limit has been reached` (also when it arrives as an SSE terminal error, reported as 502) |
| `copilot` | `quota_exceeded`, `monthly quota` |
| `opencode` | any `402`; `insufficient balance`, `out of credits` |

The markers are matched case-insensitively against every provider's body,
because gateways relay each other's errors. A per-minute rate limit stays
transient. Gemini reuses OpenAI's "exceeded your current quota" wording for its
per-minute limit, so that phrase is not a marker.

A plain `401` (an invalid, revoked or mistyped key) never fails over. The
operator has to fix the key, and moving every call to the fallback would hide
the problem. A `401` or `403` fails over only when its body carries an explicit
billing, quota, credit or disabled-account marker from the table, such as
OpenAI's `account_deactivated` or Anthropic's disabled organization.

The consolidation and bootstrap retry loops do not re-send an exhausted-quota
error two seconds later, even when it arrives as a `429`, because it is not
transient.

A quota failure opens the candidate's circuit for `llm_quota_cooldown_secs`
(default 900, accepted range 30 to 86400, env
`AI_MEMORY_LLM_QUOTA_COOLDOWN_SECS`). A longer provider retry hint, such as a
quota reset time, stretches the window up to one hour or the configured value,
whichever is longer. A transient failure that arrives while the window is open
neither shortens it nor changes its reason. The candidate gets no traffic while
its circuit is open. The first real call after the window tries it again: if it
answers, it takes over again and its circuit closes; if it is still exhausted,
that call costs one rejected request and the window starts again. Nothing
probes in the background. A restart clears the individual candidate circuits.

For queued SessionEnd and checkpoint consolidation, a direct billing failure
or a chain exhausted entirely by quota pauses claims for that consolidation
route. The server persists the pause in its data directory. New and existing
jobs stay queued without spending attempts, and existing heuristic pages remain
available. A working fallback can finish a job without pausing the queue.

While the server is running, the worker resumes with the oldest due job when
the first candidate is eligible. After a restart, the worker waits for the
latest known deadline on the route so it honors each provider's retry hint
after the individual circuits have reset. This can delay an earlier
candidate until the later deadline. A real queued success clears the pause.

Changing the consolidation route on restart also allows the worker to resume.
Replacing a credential under the same name may leave the pause in effect
until its deadline. If the route is still exhausted when work resumes, the
worker pauses again and charges only that job's actual attempt against its
retry limit. Recovery always uses a real queued job.

Example, Anthropic as primary with OpenAI taking over when the Anthropic
balance runs out:

```toml
llm_provider = "anthropic"
llm_model = "claude-sonnet-4-6"
llm_quota_cooldown_secs = 900

[[llm_fallbacks]]
provider = "openai"
model = "gpt-5.4-mini"
api_key_env = "OPENAI_API_KEY"
```

`ANTHROPIC_API_KEY` and `OPENAI_API_KEY` must both be in the server's
environment.

### When no provider can answer

A provider counts as out of service when its connection cannot be opened, or
when a gateway answers `503` with `Retry-After` and the error type
`llm_unavailable`:

```json
{"error": {"type": "llm_unavailable", "message": "no backend is ready"}}
```

With a fallback configured, the same request moves to the next candidate at
once, as it does for any transient failure. The retry hint only sets how long
the candidate's circuit stays open.

When no candidate can answer and at least one of them is out of service, the
queued consolidation pauses as a whole. The first pause lasts
`[consolidation] outage_pause_initial_secs` (default 60) and each further
outage in a row doubles it, up to `outage_pause_max_secs` (default 600). A
longer provider hint, or an open circuit, stretches the pause up to the same
maximum. `0` in either key turns the pause off.

After each pause the worker tries one due job. Only the first outage of a
sequence spends an attempt of its session, so a long outage does not use up the
queue's attempt limit. A rate limit or exhausted quota on another candidate does
not change that, because it also refuses the request before any model sees it.
There is one exception: when a try timed out or failed in another way that
leaves open whether a model received the request, the attempt is spent every
time. With a single provider, such a failure followed by an outage does not
pause the queue: the session waits out its own backoff and the others go on. A
gateway that answers `llm_unavailable` to the very request that brought its
model down cannot be told apart from one without a backend, so that session is
not charged either.

A session that is handed back without a charge comes due about a second after
the pause ends and goes behind the other due sessions, so a request that is
always refused does not block the queue. A session that joins later can still
wait for the ones already handed back, one pause each. A written page or a
definitive answer, such as a rejected request, ends the sequence. The pause
lives in memory only, so a restarted server tries at once, except that a session
handed back this way keeps its due time.

A `503` without that error type is a passing overload and keeps the behavior
described above for transient failures.

## Embedding API key fallback

Issue: #2746

The embedder has no provider chain: a vector is only comparable with vectors
from the same provider, model and dimension, so switching models during an
outage would split the index. It can change keys instead:
`embedding_fallback_api_key_envs` lists environment variables that hold reserve
API keys for the configured embedding provider:

```toml
embedding_provider = "gemini"
embedding_fallback_api_key_envs = ["GEMINI_API_KEY_B", "GEMINI_API_KEY_C"]
```

`build_embedder_with_key_fallbacks` builds one embedder per key from the same
settings, changing only the key, and wraps them in `EmbeddingKeyFallback`. The
provider's own key (here `GEMINI_API_KEY`) goes first, then the list in order.
Every key keeps the stored `(provider, model, dim)` identity, so no page is
re-embedded.

A key is set aside only when the failure is about that key:

| Failure | Next key? |
| --- | --- |
| exhausted credit or quota, any status (`LlmError::is_quota_exhausted`, same markers as above) | Yes, for `llm_quota_cooldown_secs`, or the provider's reset hint when that is longer, capped at one hour unless the cooldown itself is longer |
| `429` rate limit | Yes, for the retry hint or 30 seconds, at most one hour |
| `400`, plain `401` or `403`, `5xx`, transport errors | No, the error returns at once |

A plain `401` keeps the rule above: the key needs fixing, so the call does not
move to the next one. Overlapping failures for the same key keep the later
cooldown deadline. When the cooldown ends, the next real call probes the key
again, so a topped-up primary takes over without a restart. When every key is
cooling down, the call probes the primary and returns its error. A restart
clears the cooldowns.

Each name is read once from the environment snapshot `Config::load` takes. A
missing or empty variable stops `ai-memory serve` when it builds the embedder,
naming the variable. A non-empty list is refused for `local` and `copilot`,
which use no API key, and also when `embedding_provider` is unset, because the
keyless local default would otherwise run and ignore the keys. The list lives
in `config.toml`, like the other fallback lists. The server log names a key only by its position, never by its value.

## Gemini Decisions API key fallback

Issue: #3559

`reranker = "gemini-decisions"` sends each search with one API key.
`gemini_decisions_fallback_api_key_envs` lists environment variables that hold
fallback keys for it, the way `embedding_fallback_api_key_envs` does for the
embedder:

```toml
reranker = "gemini-decisions"
gemini_decisions_fallback_api_key_envs = ["GEMINI_API_KEY_B", "GEMINI_API_KEY_C"]
```

Every search starts with the primary key: `GEMINI_API_KEY` (or
`GOOGLE_API_KEY`) on the direct path, or the credential
`rerank_endpoint.api_key_env` names on a `[rerank_endpoint]` gateway. The
listed keys follow in order, sent in the same header to the same destination.
The rules are those of the [embedding API key fallback](#embedding-api-key-fallback),
through the same code: a failure that would move an embedding call to its next
key moves the search to the next key, and any other failure, such as a bad
request, a rejected key, an outage or a timeout, ends the search at once and
keeps the fused order.

The keys one search tries share its foreground LLM slot, its request body, one
`rerank` workload record and the `rerank_timeout_secs` budget: a later key gets
only the time the earlier ones left. Whichever key sends it, the request never
follows a redirect and no upstream error body leaves the adapter. A loopback
test origin on the direct path gets no key, the listed ones included.

Each name is read once from the environment snapshot `Config::load` takes. A
missing or empty variable stops `ai-memory serve` when it builds the reranker,
naming the variable. A non-empty list is refused with a loopback gateway that
has no `api_key_env`, since that gateway gets no credential, and ignored with a
startup warning under any other reranker. The list lives in `config.toml`, like
the other fallback lists. The server log names a key only by its position,
never by its value.

## Health reporting

`ProviderHealth` preserves the global LLM role and its candidate list.
The `llm_task_chains` field reports each explicit task override separately,
with its provider, model, status and candidate list. Task-only configurations
keep the global role disabled while recording their own workload metrics.
Per-candidate state contains:

- provider and model;
- configured / last-selected state;
- last success or error timestamp;
- redacted error class (`quota-exhausted` for a credit or quota failure) and
  HTTP status when available;
- circuit-open-until timestamp and `circuit_reason` (`transient` or
  `quota-exhausted`) while it is open.

`ai-memory status` prints a headline when the primary is out of credit or
quota, for example
`primary anthropic/claude-sonnet-4-6 exhausted (credit/quota); using fallback openai/gpt-5.4-mini`,
and marks that candidate `out of credit/quota; skipped until <time>, then
probed again`.

Status records only calls the server already made. It does not probe fallbacks
or trigger background recovery traffic.

The server log carries the same events as they happen, with the same redacted
fields and never a response body. A transient failure logs a warning naming
the failing candidate's provider, model, chain position, error class, HTTP
status and cooldown; that is the only place the failing model shows up,
because callers such as the reranker label the chain with its first
candidate. A quota failure logs its own warning (`out of credit or quota`) with
the same redacted fields and the quota cooldown. A deterministic failure logs
at debug level, since the caller reports the returned error itself. An info
line records each change of the candidate that answers, so a primary that
stays down yields one line, not one per call.

## Tests

1. Unit-test chain order with fake `LlmProvider` instances.
2. Verify all four trait methods preserve request/schema/operation id.
3. Verify `429`, `5xx`, timeout, and connection failures advance; verify
   deterministic errors stop on the first candidate. Verify each provider's
   credit/quota body advances (unit fixtures in `quota.rs`, real providers
   against a local mock in `tests/suite/fallback_provider.rs`), that the
   exhausted candidate is skipped for the quota window and probed after it,
   and that a plain invalid-key `401` does not advance.
4. Verify an open circuit skips only its `(provider, model)` candidate and a
   success closes it.
5. Test configuration validation, including missing/empty profiles and missing
   credentials, through `Config::load()` without reading a real home directory;
   a missing credential is checked by `require_llm_fallback_credentials()` and
   `llm_provider_chain()`, not by `load`.
6. Test health snapshots for candidate labels and redaction.
7. Keep existing single-provider config tests byte-for-byte compatible.

## Delivery sequence

1. Add profile parsing, validation, and tests with no behavior change when no
   fallback profile exists.
2. Add the `FallbackLlmProvider` wrapper and focused fake-provider tests.
3. Wire it into `serve`, extend passive health, and add the configuration and
   status documentation plus `CHANGELOG.md` entry.
4. Run the workspace gates and manual `llm-test` cases against a local
OpenAI-compatible endpoint that first returns a transient failure and then a
valid structured completion.
