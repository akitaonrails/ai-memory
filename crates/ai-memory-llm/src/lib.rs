//! LLM provider abstraction for ai-memory.
//!
//! Each provider ships with a *native, typed*
//! `reqwest`-based client — never a generic gateway. The cognee
//! issue tracker showed that LiteLLM + Instructor silently drop
//! unknown kwargs, which makes the wrapper layer drift away from
//! the provider's wire protocol over time (#2840, #2608, #2782).
//! Our clients deserialise into named structs that `serde` rejects
//! on unknown fields, surfacing breakage immediately.
//!
//! Structured-output strategies:
//!
//! * **Anthropic**: `tools[0]` is set to a single tool whose input
//!   schema we want filled. Models that accept a forced tool get
//!   `tool_choice = "tool"`; models that reject it keep the default `auto`
//!   and may return either a `tool_use` block or the JSON object as text.
//! * **OpenAI**: `response_format = { type: "json_schema", strict: true }`.
//! * **OpenAI OAuth/Codex**: ChatGPT/Codex Responses API with
//!   `text.format = { type: "json_schema", strict: true }`.
//! * **OpenCode Zen/Go**: model-published Responses, Anthropic Messages, or
//!   OpenAI-compatible Chat Completions transport.
//! * **GitHub Copilot**: GitHub token exchange to a short-lived Copilot API
//!   token, then OpenAI-style Chat Completions with JSON schema format.
//! * **Gemini**: `generationConfig.responseMimeType = "application/json"`
//!   plus `responseSchema` (OpenAPI 3 subset; `$ref`s inlined,
//!   Draft-2020-12 keywords stripped before send).
//! * **Vertex**: the same Gemini request through Vertex AI, with an OAuth
//!   token from Google Application Default Credentials instead of an API key.
//! * **Bedrock**: the Converse API with a single `result` tool, forced through
//!   `toolChoice` on the models that accept it (Claude, Nova) and left on
//!   `auto` elsewhere, where the JSON may come back as text.
//! * **Cursor**: the logged-in `agent` CLI in `--mode ask`. No HTTP client
//!   and no copied token; `--yolo` is never passed and the child gets an
//!   allowlisted environment because the prompt is captured session text.
//!   The CLI has no schema mode: the schema rides in the prompt, the answer
//!   is parsed leniently, and serde deserialisation is the only validation.
//! * **OpenAI-compat** (Ollama, vLLM, LM Studio): we ask for
//!   `response_format: { type: "json_object" }` when supported,
//!   otherwise parse the first balanced `{…}` from the text body.
//!   No tenacity-style 8-128s backoff (cognee #2840 lesson).

/// Default per-request timeout applied by every chat provider.
///
/// 300s tolerates Ollama / llama-swap cold-loading a 30B+ model from disk
/// on first request. Once `OLLAMA_KEEP_ALIVE` keeps it warm, subsequent
/// requests return in seconds — but the first one after the model unloaded
/// needs the headroom. Slow hosted gateways that stream long completions
/// may need more; operators override it with `AI_MEMORY_LLM_TIMEOUT_SECS`
/// (read once by `Config::load`, applied to every chat provider).
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 300;

/// `User-Agent` ai-memory sends on provider requests.
///
/// `reqwest` sends no `User-Agent` at all unless one is configured, so every
/// ai-memory provider request used to arrive anonymous. Gateways increasingly
/// require callers to identify themselves — OpenCode asks for a
/// specific agent ("no broad user agents") and reports traffic without one as
/// an unknown client — and an unattributable request is the one a rate
/// limiter throttles first.
///
/// Layered *under* `AI_MEMORY_LLM_HEADERS` by
/// [`factory::build_provider`], so an operator can still override it. The
/// Copilot provider keeps [`copilot::COPILOT_USER_AGENT`] instead: GitHub's
/// Copilot API expects the editor-plugin agent and rejects requests without
/// it.
pub const DEFAULT_USER_AGENT: &str = concat!("ai-memory/", env!("CARGO_PKG_VERSION"));

/// `HTTP-Referer` ai-memory sends to OpenRouter.
///
/// OpenRouter attributes usage to an app on its public leaderboard by
/// `HTTP-Referer` and [`OPENROUTER_X_TITLE`]; without them, ai-memory's
/// requests show up unattributed. Layered under `AI_MEMORY_LLM_HEADERS` by
/// [`factory::build_provider`] only when the `openai-compat` base URL points
/// at `openrouter.ai`, so a non-OpenRouter compat endpoint (Ollama, vLLM,
/// LM Studio) never receives these.
pub const OPENROUTER_HTTP_REFERER: &str = "https://github.com/akitaonrails/ai-memory";

/// `X-Title` ai-memory sends to OpenRouter. See [`OPENROUTER_HTTP_REFERER`].
pub const OPENROUTER_X_TITLE: &str = "ai-memory";

pub mod anthropic;
pub mod auth;
pub mod bedrock;
pub mod codex;
pub mod copilot;
pub mod cursor_agent;
pub mod decisions;
pub mod embedding;
pub mod embedding_capacity;
pub mod embedding_key_fallback;
pub mod error;
pub mod factory;
pub mod fallback;
pub mod gemini;
pub mod gemini_decisions;
pub mod google;
pub mod google_auth;
pub mod health;
#[cfg(feature = "local-embeddings")]
pub mod local;
#[cfg(feature = "local-embeddings")]
pub mod local_rerank;
pub mod oidc;
pub mod openai;
pub mod openai_compat;
pub mod openai_oauth;
pub mod opencode;
pub mod owner_only;
pub mod provider;
pub mod rerank_api;
pub mod reranker;
pub mod routes;
pub mod scheduler;
pub mod temperature;
pub mod types;

mod api_key_file;
mod auth_file;
mod codex_responses;
mod gemini_decisions_key_rotation;
mod quota;
mod redirect;
mod response;
mod stored_token;
#[cfg(test)]
mod test_log_capture;
mod text;

pub use anthropic::AnthropicProvider;
pub use auth::{
    AuthRequirement, CodexAuth, CopilotAuth, Credential, CredentialSource, CursorAuth,
    ProviderAuth, VertexAuth,
};
pub use bedrock::{
    BedrockProvider, DEFAULT_MODEL as BEDROCK_DEFAULT_MODEL, bedrock_runtime_base_url,
};
pub use codex::CodexProvider;
pub use copilot::{
    COPILOT_DEFAULT_EMBED_DIM, COPILOT_DEFAULT_EMBED_MODEL, COPILOT_INTEGRATION_ID,
    CopilotEmbedder, CopilotProvider, CopilotToken, DEFAULT_COPILOT_API_BASE_URL,
    GITHUB_ACCESS_TOKEN_URL, GITHUB_COPILOT_CLIENT_ID, GITHUB_COPILOT_TOKEN_URL,
    GITHUB_DEVICE_CODE_URL,
};
pub use cursor_agent::{
    CURSOR_DEFAULT_MODEL, CursorAgentProvider, cursor_child_env, cursor_executable,
};
pub use decisions::DecisionsReranker;
pub use embedding::{
    Embedder, OpenAiCompatEmbedder, OpenAiEmbedder, QueryVector, SyntheticEmbedder, VoyageEmbedder,
    cosine, embed_search_query,
};
pub use embedding_capacity::{EmbeddingCapacity, local_capacity};
pub use embedding_key_fallback::EmbeddingKeyFallback;
pub use error::{FailoverClass, LlmError, LlmResult, ProviderOutage};
pub use factory::{
    EmbedderChoice, EmbedderConfig, ProviderChoice, ProviderConfig, build_embedder,
    build_embedder_with_key_fallbacks, build_provider, default_embedding_dim,
    try_default_embedding_dim,
};
pub use fallback::{CIRCUIT_COOLDOWN, Candidate, DEFAULT_QUOTA_COOLDOWN, FallbackLlmProvider};
pub use gemini::{GeminiProvider, vertex_base_url};
pub use gemini_decisions::{
    DEFAULT_MODEL as GEMINI_DECISIONS_DEFAULT_MODEL, GeminiDecisionsReranker,
    MAX_MODEL_BYTES as GEMINI_DECISIONS_MAX_MODEL_BYTES,
};
pub use google::{DEFAULT_MODEL as GOOGLE_DEFAULT_EMBED_MODEL, GoogleEmbedder};
pub use health::{
    CandidateHealth, LlmRunOutcome, LlmRunRecord, LlmTaskChainHealthSnapshot,
    LlmWorkloadHealthSnapshot, MAX_RECENT_LLM_RUNS, ProviderHealth, ProviderHealthSnapshot,
    ProviderHealthStatus, ProviderRoleHealthSnapshot, error_status_and_message,
};
#[cfg(feature = "local-embeddings")]
pub use local::{
    BGE_SMALL_EN_V15_MODEL, DEFAULT_LOCAL_MODEL, LOCAL_DIM, LOCAL_MODEL, LOCAL_MODELS,
    LocalEmbedder, LocalModelSpec, MULTILINGUAL_E5_SMALL_MODEL, Pooling, fetch_model,
    fetch_model_for, model_dir, model_dir_for, model_present, model_present_for,
    resolve_local_model,
};
#[cfg(feature = "local-embeddings")]
pub use local_rerank::{
    DEFAULT_LOCAL_RERANK_MODEL, HS_RERANK_1_FILES, LOCAL_RERANK_APPROX_DOWNLOAD_MB,
    LOCAL_RERANK_BASE_URL, LOCAL_RERANK_DIR, LOCAL_RERANK_MODEL, LOCAL_RERANK_REVISION,
    LocalRerankSpec, LocalReranker, fetch_local_rerank_model, fetch_local_rerank_model_for,
    local_rerank_model_dir, local_rerank_model_dir_for, local_rerank_model_present,
    local_rerank_model_present_for,
};
pub use oidc::{
    DeviceAuthorizationResponse, OIDC_DEFAULT_SCOPE, OidcDiscovery, OidcExtras, OidcToken,
    OidcTokenResponse, PollOutcome, discover, poll_token_once, refresh_access_token,
    request_device_code,
};
pub use openai::OpenAiProvider;
pub use openai_compat::OpenAiCompatProvider;
pub use openai_oauth::{
    CODEX_CLIENT_ID, CODEX_RESPONSES_URL, OPENAI_OAUTH_AUTH_URL, OPENAI_OAUTH_ISSUER,
    OPENAI_OAUTH_TOKEN_URL, OpenAiExtras, OpenAiOAuthProvider, OpenAiOAuthToken,
    OpenAiOAuthTokenResponse,
};
pub use opencode::{
    OPENCODE_DEFAULT_MODEL, OPENCODE_GO_BASE_URL, OPENCODE_SESSION_HEADER, OpenCodeProvider,
};
pub use provider::{LlmProvider, complete_structured, complete_structured_with_operation_id};
pub use rerank_api::RerankApiReranker;
pub use reranker::{
    LlmRerankFormat, LlmReranker, RerankCandidate, RerankScore, RerankStage, Reranker,
};
pub use response::{provider_error, provider_error_body};
pub use routes::LlmProviders;
pub use scheduler::{
    DEFAULT_LLM_MAX_BACKGROUND_PER_PROJECT, DEFAULT_LLM_MAX_CONCURRENT, LlmSchedulerConfig,
    LlmSchedulerSnapshot, LlmSlotPermit, LlmSlotScheduler, ScheduledLlmProvider,
};
pub use stored_token::StoredOAuthToken;
pub use types::{
    ChatMessage, ChatRequest, ChatResponse, ExtraHeaders, LlmOperationId, LlmSubject, LlmWorkload,
    ReasoningEffort, Role, StructuredResponse, Usage,
};

// Integration tests compile into this crate's test harness instead of a
// separate binary: every test binary is another link and, on macOS and
// Windows, another first-run malware scan. They still exercise only the
// public API; `extern crate self` lets them keep addressing it by crate name.
#[cfg(test)]
extern crate self as ai_memory_llm;
#[cfg(test)]
#[path = "../tests/suite/mod.rs"]
mod integration;
