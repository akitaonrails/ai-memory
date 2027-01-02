//! Google Gemini client, for the Generative Language API (AI Studio, API key)
//! and for Vertex AI (Google Cloud, Application Default Credentials). Both
//! take the same `generateContent` request and return the same response; only
//! the URL and the credential differ.
//!
//! Structured-output strategy: ask for `responseMimeType:
//! application/json` plus a `responseSchema` — Gemini's native JSON
//! mode. The schema is a *subset* of OpenAPI 3, so we normalise
//! schemars output (Draft 2020-12) by inlining `$ref`s out of
//! `$defs` / `definitions` and stripping keywords Gemini rejects
//! (`$schema`, `additionalProperties`, `oneOf`, `allOf`, `const`,
//! …). See [`prepare_schema_for_gemini`].

use std::time::Duration;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::auth::VertexAuth;
use crate::error::{LlmError, LlmResult};
use crate::google_auth::GoogleAdcTokenSource;
use crate::provider::LlmProvider;
use crate::response::{provider_error, response_json_limited};
use crate::types::{
    ChatRequest, ChatResponse, ExtraHeaders, LlmOperationId, ReasoningEffort, Role,
    StructuredResponse, Usage,
};

/// Default Gemini API base.
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";

/// Vertex AI host for `location`. `global` has no regional prefix.
#[must_use]
pub fn vertex_base_url(location: &str) -> String {
    if location == "global" {
        "https://aiplatform.googleapis.com".to_string()
    } else {
        format!("https://{location}-aiplatform.googleapis.com")
    }
}

fn is_vertex_location(location: &str) -> bool {
    !location.is_empty()
        && location
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Project ids, project numbers and legacy domain-scoped ids (`example.com:p`).
fn is_project_id(project: &str) -> bool {
    !project.is_empty()
        && project.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b':')
        })
}

enum GeminiEndpoint {
    AiStudio {
        api_key: SecretString,
    },
    Vertex {
        tokens: Box<GoogleAdcTokenSource>,
        project: Option<String>,
        location: String,
    },
}

/// Gemini-backed provider.
pub struct GeminiProvider {
    client: reqwest::Client,
    endpoint: GeminiEndpoint,
    base_url: String,
    model: String,
    timeout: Duration,
    reasoning_effort: Option<ReasoningEffort>,
    extra_headers: ExtraHeaders,
}

impl GeminiProvider {
    /// Construct a provider given an API key and model id (e.g.
    /// `gemini-3.5-flash`).
    ///
    /// # Errors
    /// Returns a `reqwest::Error` if the HTTP client cannot be built.
    pub fn new(api_key: SecretString, model: impl Into<String>) -> LlmResult<Self> {
        let client = reqwest::Client::builder()
            .redirect(crate::redirect::same_origin_redirects())
            .build()?;
        Ok(Self {
            client,
            endpoint: GeminiEndpoint::AiStudio { api_key },
            base_url: DEFAULT_BASE_URL.to_string(),
            model: model.into(),
            timeout: Duration::from_secs(crate::DEFAULT_REQUEST_TIMEOUT_SECS),
            reasoning_effort: None,
            extra_headers: ExtraHeaders::default(),
        })
    }

    /// Construct a provider that calls Gemini through Vertex AI, billed to a
    /// Google Cloud project.
    ///
    /// # Errors
    /// Returns a `reqwest::Error` if an HTTP client cannot be built.
    pub fn new_vertex(auth: VertexAuth, model: impl Into<String>) -> LlmResult<Self> {
        // The location becomes part of the host name and the project part of
        // the path; anything outside Google's own alphabets could move the
        // bearer token to another host.
        if !is_vertex_location(&auth.location) {
            return Err(LlmError::NotConfigured(format!(
                "GOOGLE_CLOUD_LOCATION={} is not a Vertex AI location (e.g. global, us-central1)",
                auth.location
            )));
        }
        if let Some(project) = &auth.project
            && !is_project_id(project)
        {
            return Err(LlmError::NotConfigured(format!(
                "GOOGLE_CLOUD_PROJECT={project} is not a Google Cloud project id"
            )));
        }
        let client = reqwest::Client::builder()
            .redirect(crate::redirect::same_origin_redirects())
            .build()?;
        Ok(Self {
            client,
            base_url: vertex_base_url(&auth.location),
            endpoint: GeminiEndpoint::Vertex {
                tokens: Box::new(GoogleAdcTokenSource::new(auth.credentials_file)?),
                project: auth.project,
                location: auth.location,
            },
            model: model.into(),
            timeout: Duration::from_secs(crate::DEFAULT_REQUEST_TIMEOUT_SECS),
            reasoning_effort: None,
            extra_headers: ExtraHeaders::default(),
        })
    }

    /// Override the API base URL (mostly for tests against wiremock).
    #[must_use]
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// Override the per-request timeout (default
    /// [`crate::DEFAULT_REQUEST_TIMEOUT_SECS`]).
    #[must_use]
    pub fn with_timeout_secs(mut self, secs: u64) -> Self {
        self.timeout = Duration::from_secs(secs);
        self
    }

    /// Configure reasoning / thinking effort for Gemini and Vertex requests.
    /// `None` preserves the provider default (`thinkingBudget: 0` on
    /// 2.5/3.5/3.8 Flash non-lite; omitted elsewhere so the model default
    /// applies).
    #[must_use]
    pub fn with_reasoning_effort(mut self, effort: Option<ReasoningEffort>) -> Self {
        self.reasoning_effort = effort;
        self
    }

    /// Attach operator-configured headers to every chat request. The factory
    /// calls this with `ProviderConfig::extra_headers`.
    #[must_use]
    pub fn with_extra_headers(mut self, headers: ExtraHeaders) -> Self {
        self.extra_headers = headers;
        self
    }
}

#[derive(Debug, Serialize)]
struct GeminiRequest<'a> {
    contents: Vec<GeminiContent<'a>>,
    #[serde(rename = "systemInstruction", skip_serializing_if = "Option::is_none")]
    system_instruction: Option<GeminiSystem<'a>>,
    #[serde(rename = "generationConfig")]
    generation_config: GeminiGenerationConfig,
}

#[derive(Debug, Serialize)]
struct GeminiContent<'a> {
    role: &'static str,
    parts: Vec<GeminiPart<'a>>,
}

#[derive(Debug, Serialize)]
struct GeminiPart<'a> {
    text: &'a str,
}

#[derive(Debug, Serialize)]
struct GeminiSystem<'a> {
    parts: Vec<GeminiPart<'a>>,
}

#[derive(Debug, Serialize)]
struct GeminiGenerationConfig {
    #[serde(rename = "maxOutputTokens")]
    max_output_tokens: u32,
    #[serde(rename = "thinkingConfig", skip_serializing_if = "Option::is_none")]
    thinking_config: Option<GeminiThinkingConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(rename = "responseMimeType", skip_serializing_if = "Option::is_none")]
    response_mime_type: Option<&'static str>,
    #[serde(rename = "responseSchema", skip_serializing_if = "Option::is_none")]
    response_schema: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
enum GeminiThinkingLevel {
    Minimal,
    Low,
    Medium,
    High,
    #[serde(rename = "XHIGH")]
    XHigh,
}

/// Mutually exclusive `generationConfig.thinkingConfig` payload: Gemini rejects
/// requests that send both `thinkingBudget` and `thinkingLevel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(untagged)]
enum GeminiThinkingConfig {
    Budget {
        #[serde(rename = "thinkingBudget")]
        thinking_budget: i32,
    },
    Level {
        #[serde(rename = "thinkingLevel")]
        thinking_level: GeminiThinkingLevel,
    },
}

#[derive(Debug, Deserialize)]
struct GeminiResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(rename = "usageMetadata", default)]
    usage_metadata: Option<GeminiUsage>,
    #[serde(rename = "modelVersion", default)]
    model_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GeminiCandidate {
    #[serde(default)]
    content: Option<GeminiCandidateContent>,
    #[serde(rename = "finishReason", default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GeminiCandidateContent {
    #[serde(default)]
    parts: Vec<GeminiResponsePart>,
}

#[derive(Debug, Deserialize)]
struct GeminiResponsePart {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: bool,
}

#[derive(Debug, Deserialize)]
struct GeminiUsage {
    #[serde(rename = "promptTokenCount", default)]
    prompt_token_count: Option<u32>,
    #[serde(rename = "candidatesTokenCount", default)]
    candidates_token_count: Option<u32>,
}

impl GeminiUsage {
    fn reported(self) -> Option<Usage> {
        Usage::from_counts(self.prompt_token_count, self.candidates_token_count)
    }
}

#[async_trait]
impl LlmProvider for GeminiProvider {
    fn name(&self) -> &'static str {
        match self.endpoint {
            GeminiEndpoint::AiStudio { .. } => "gemini",
            GeminiEndpoint::Vertex { .. } => "vertex",
        }
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn complete(&self, request: ChatRequest) -> LlmResult<ChatResponse> {
        let body = self.build_request(&request, None);
        let response: GeminiResponse = self.post(&body).await?;
        Ok(self.to_chat_response(response))
    }

    async fn complete_structured_raw(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
    ) -> LlmResult<serde_json::Value> {
        Ok(self
            .complete_structured_with_usage(request, schema, None)
            .await?
            .value)
    }

    async fn complete_structured_with_usage(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
        _operation_id: Option<LlmOperationId>,
    ) -> LlmResult<StructuredResponse> {
        let prepared = prepare_schema_for_gemini(schema)?;
        let body = self.build_request(&request, Some(prepared));
        let response: GeminiResponse = self.post(&body).await?;
        // MAX_TOKENS is an output-budget stop, even when the partial text
        // happens to parse. Preserve it for callers that split the batch.
        // https://ai.google.dev/api/generate-content#FinishReason
        if response
            .candidates
            .first()
            .and_then(|candidate| candidate.finish_reason.as_deref())
            == Some("MAX_TOKENS")
        {
            return Err(LlmError::TruncatedResponse {
                model: self.model.clone(),
                completion_tokens: response
                    .usage_metadata
                    .as_ref()
                    .and_then(|usage| usage.candidates_token_count),
            });
        }
        let text = first_text(&response).ok_or_else(|| {
            LlmError::UnexpectedShape("gemini response had no candidate text".into())
        })?;
        Ok(StructuredResponse {
            value: serde_json::from_str(&text)?,
            usage: response.usage_metadata.and_then(GeminiUsage::reported),
        })
    }
}

impl GeminiProvider {
    fn build_request<'a>(
        &'a self,
        request: &'a ChatRequest,
        response_schema: Option<serde_json::Value>,
    ) -> GeminiRequest<'a> {
        let contents = request
            .messages
            .iter()
            .map(|m| GeminiContent {
                role: match m.role {
                    Role::User => "user",
                    // Gemini's role for the assistant turn is "model".
                    Role::Assistant => "model",
                },
                parts: vec![GeminiPart { text: &m.content }],
            })
            .collect();
        let system_instruction = request.system.as_deref().map(|s| GeminiSystem {
            parts: vec![GeminiPart { text: s }],
        });
        let response_mime_type = response_schema.as_ref().map(|_| "application/json");
        GeminiRequest {
            contents,
            system_instruction,
            generation_config: GeminiGenerationConfig {
                max_output_tokens: request.max_tokens,
                thinking_config: thinking_config_for(&self.model, self.reasoning_effort),
                temperature: request.temperature,
                response_mime_type,
                response_schema,
            },
        }
    }

    fn to_chat_response(&self, response: GeminiResponse) -> ChatResponse {
        let text = first_text(&response).unwrap_or_default();
        let model = response.model_version.unwrap_or_else(|| self.model.clone());
        ChatResponse {
            text,
            usage: response.usage_metadata.and_then(GeminiUsage::reported),
            model,
        }
    }

    async fn post<B: Serialize, R: DeserializeOwned>(&self, body: &B) -> LlmResult<R> {
        let base = self.base_url.trim_end_matches('/');
        let builder = match &self.endpoint {
            GeminiEndpoint::AiStudio { api_key } => {
                let url = format!("{base}/v1beta/models/{}:generateContent", self.model);
                debug!(url, "POST gemini");
                self.client
                    .post(&url)
                    .header("x-goog-api-key", api_key.expose_secret())
            }
            GeminiEndpoint::Vertex {
                tokens,
                project,
                location,
            } => {
                let project = match project {
                    Some(project) => project.clone(),
                    None => tokens.project().await?.ok_or_else(|| {
                        LlmError::NotConfigured(format!(
                            "GOOGLE_CLOUD_PROJECT: the vertex provider needs a Google Cloud \
                             project and {} names none",
                            tokens.credentials_file().display()
                        ))
                    })?,
                };
                if !is_project_id(&project) {
                    return Err(LlmError::NotConfigured(format!(
                        "{} names project {project}, which is not a Google Cloud project id; \
                         set GOOGLE_CLOUD_PROJECT",
                        tokens.credentials_file().display()
                    )));
                }
                let url = format!(
                    "{base}/v1/projects/{project}/locations/{location}/publishers/google/models/{}:generateContent",
                    self.model
                );
                debug!(url, "POST vertex");
                let token = tokens.access_token().await?;
                self.client.post(&url).bearer_auth(token.expose_secret())
            }
        };
        let request = self.extra_headers.apply(
            builder
                .timeout(self.timeout)
                .header("content-type", "application/json"),
        );
        let resp = request.json(body).send().await?;
        if !resp.status().is_success() {
            // A revoked or rotated credential keeps failing until the next
            // refresh; drop the cache so the next call re-reads the file.
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED
                && let GeminiEndpoint::Vertex { tokens, .. } = &self.endpoint
            {
                tokens.invalidate().await;
            }
            return Err(provider_error(resp).await);
        }
        response_json_limited::<R>(resp).await
    }
}

/// Thinking configuration capabilities by Gemini model family, modeled from
/// the official Gemini API and Vertex AI documentation:
/// - <https://ai.google.dev/gemini-api/docs/thinking#thinking-levels>
/// - <https://ai.google.dev/gemini-api/docs/openai#thinking>
/// - <https://docs.cloud.google.com/vertex-ai/generative-ai/docs/thinking>
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GeminiThinkingProfile {
    /// Gemini 2.5 models use `thinkingBudget` only (`thinkingLevel` returns 400).
    /// Flash and Flash-Lite accept `0` to turn thinking off; Pro cannot disable it.
    Budget25 { can_disable: bool },
    /// Gemini 3 Flash, 3.1 Flash-Lite, 3.5 Flash / Flash-Lite, and 3.6 Flash:
    /// `thinkingLevel` in `MINIMAL | LOW | MEDIUM | HIGH`.
    LevelMinimalToHigh,
    /// Gemini 3.1 Pro, 3.7 Flash, 3.8 Flash, and Gemini 4 Carbon / Argon:
    /// `thinkingLevel` in `LOW | MEDIUM | HIGH` (`MINIMAL` and `XHIGH` return 400).
    LevelLowToHigh,
    /// Gemini 3 Pro (non-image): `thinkingLevel` in `LOW | HIGH` only.
    LevelLowOrHigh,
    /// Gemini 4 Neon and Hydrogen: `thinkingLevel` in `LOW | MEDIUM | HIGH | XHIGH`
    /// (`MINIMAL` and `thinkingBudget` return 400).
    LevelLowToXHigh,
}

impl GeminiThinkingProfile {
    fn parse(model: &str) -> Option<Self> {
        let lower = model.to_ascii_lowercase();
        let (_, rest) = lower.split_once("gemini-")?;
        // Image, live, TTS, and native-audio models follow separate thinking
        // rules (or reject thinking levels on generateContent); leave them unset.
        if rest.contains("-image")
            || rest.contains("-live")
            || rest.contains("-tts")
            || rest.contains("-native-audio")
        {
            return None;
        }
        if matches_model_prefix(rest, "4-neon") || matches_model_prefix(rest, "4-hydrogen") {
            return Some(Self::LevelLowToXHigh);
        }
        if matches_model_prefix(rest, "4-carbon") || matches_model_prefix(rest, "4-argon") {
            return Some(Self::LevelLowToHigh);
        }
        if (matches_model_prefix(rest, "3.8-flash") || matches_model_prefix(rest, "3.7-flash"))
            && !rest.contains("-lite")
        {
            return Some(Self::LevelLowToHigh);
        }
        if matches_model_prefix(rest, "3.6-flash")
            || matches_model_prefix(rest, "3.5-flash")
            || matches_model_prefix(rest, "3.1-flash-lite")
            || matches_model_prefix(rest, "3-flash")
        {
            return Some(Self::LevelMinimalToHigh);
        }
        if matches_model_prefix(rest, "3.1-pro") {
            return Some(Self::LevelLowToHigh);
        }
        if matches_model_prefix(rest, "3-pro") {
            return Some(Self::LevelLowOrHigh);
        }
        if matches_model_prefix(rest, "2.5-flash") {
            return Some(Self::Budget25 { can_disable: true });
        }
        if matches_model_prefix(rest, "2.5-pro") {
            return Some(Self::Budget25 { can_disable: false });
        }
        None
    }

    fn config_for(self, effort: ReasoningEffort) -> GeminiThinkingConfig {
        match self {
            // Token budgets follow Google's published reasoning_effort ->
            // thinking_budget table: 0 (off on 2.5 Flash / Flash-Lite),
            // 1,024 (minimal/low), 8,192 (medium), 24,576 (high+).
            Self::Budget25 { can_disable } => {
                let thinking_budget = match effort {
                    ReasoningEffort::None if can_disable => 0,
                    ReasoningEffort::None | ReasoningEffort::Minimal | ReasoningEffort::Low => {
                        1_024
                    }
                    ReasoningEffort::Medium => 8_192,
                    ReasoningEffort::High
                    | ReasoningEffort::XHigh
                    | ReasoningEffort::Max
                    | ReasoningEffort::Ultra
                    | ReasoningEffort::Persistent => 24_576,
                };
                GeminiThinkingConfig::Budget { thinking_budget }
            }
            Self::LevelMinimalToHigh => GeminiThinkingConfig::Level {
                thinking_level: match effort {
                    ReasoningEffort::None | ReasoningEffort::Minimal => {
                        GeminiThinkingLevel::Minimal
                    }
                    ReasoningEffort::Low => GeminiThinkingLevel::Low,
                    ReasoningEffort::Medium => GeminiThinkingLevel::Medium,
                    ReasoningEffort::High
                    | ReasoningEffort::XHigh
                    | ReasoningEffort::Max
                    | ReasoningEffort::Ultra
                    | ReasoningEffort::Persistent => GeminiThinkingLevel::High,
                },
            },
            Self::LevelLowToHigh => GeminiThinkingConfig::Level {
                thinking_level: match effort {
                    ReasoningEffort::None | ReasoningEffort::Minimal | ReasoningEffort::Low => {
                        GeminiThinkingLevel::Low
                    }
                    ReasoningEffort::Medium => GeminiThinkingLevel::Medium,
                    ReasoningEffort::High
                    | ReasoningEffort::XHigh
                    | ReasoningEffort::Max
                    | ReasoningEffort::Ultra
                    | ReasoningEffort::Persistent => GeminiThinkingLevel::High,
                },
            },
            Self::LevelLowOrHigh => GeminiThinkingConfig::Level {
                thinking_level: match effort {
                    ReasoningEffort::None | ReasoningEffort::Minimal | ReasoningEffort::Low => {
                        GeminiThinkingLevel::Low
                    }
                    ReasoningEffort::Medium
                    | ReasoningEffort::High
                    | ReasoningEffort::XHigh
                    | ReasoningEffort::Max
                    | ReasoningEffort::Ultra
                    | ReasoningEffort::Persistent => GeminiThinkingLevel::High,
                },
            },
            Self::LevelLowToXHigh => GeminiThinkingConfig::Level {
                thinking_level: match effort {
                    ReasoningEffort::None | ReasoningEffort::Minimal | ReasoningEffort::Low => {
                        GeminiThinkingLevel::Low
                    }
                    ReasoningEffort::Medium => GeminiThinkingLevel::Medium,
                    ReasoningEffort::High => GeminiThinkingLevel::High,
                    ReasoningEffort::XHigh
                    | ReasoningEffort::Max
                    | ReasoningEffort::Ultra
                    | ReasoningEffort::Persistent => GeminiThinkingLevel::XHigh,
                },
            },
        }
    }
}

fn matches_model_prefix(rest: &str, prefix: &str) -> bool {
    rest == prefix
        || rest
            .strip_prefix(prefix)
            .is_some_and(|tail| tail.starts_with('-'))
}

fn thinking_config_for(
    model: &str,
    effort: Option<ReasoningEffort>,
) -> Option<GeminiThinkingConfig> {
    match effort {
        // `none` must never think more than leaving the key unset: the Flash
        // models whose unset default is `thinkingBudget: 0` keep it.
        Some(ReasoningEffort::None) => GeminiThinkingProfile::parse(model).map(|p| {
            default_thinking_config_for(model)
                .unwrap_or_else(|| p.config_for(ReasoningEffort::None))
        }),
        Some(effort) => GeminiThinkingProfile::parse(model).map(|p| p.config_for(effort)),
        None => default_thinking_config_for(model),
    }
}

fn default_thinking_config_for(model: &str) -> Option<GeminiThinkingConfig> {
    let model = model.to_ascii_lowercase();
    // These matches are substring matches, so `gemini-N.5-flash` also covers
    // `gemini-N.5-flash-lite`. That is correct for 2.5 and WRONG for 3.5:
    // verified against the live API, `gemini-2.5-flash-lite` accepts
    // `thinkingConfig.thinkingBudget = 0` (HTTP 200) while
    // `gemini-3.5-flash-lite` rejects the field outright (HTTP 400,
    // "Request contains an invalid argument") and succeeds only when it is
    // omitted. Sending it there breaks every call for that model.
    //
    // So 3.5 excludes `-lite` explicitly and 2.5 keeps its existing
    // behaviour unchanged — narrowing 2.5 as well would re-enable its
    // default thinking and let hidden thought tokens truncate strict JSON,
    // which is the whole reason this function exists.
    //
    // 3.8 Flash thinks by default too (229 hidden thought tokens on a short
    // structured prompt, verified against the live API) and accepts
    // `thinkingBudget = 0` (HTTP 200, 0 thought tokens, half the latency).
    // Its `-lite` variant is unverified, so it is excluded the same way as
    // 3.5's rather than assumed to accept the field.
    let is_25_flash = model.contains("gemini-2.5-flash");
    let is_35_flash_non_lite = model.contains("gemini-3.5-flash") && !model.contains("-lite");
    let is_38_flash_non_lite = model.contains("gemini-3.8-flash") && !model.contains("-lite");
    if is_25_flash || is_35_flash_non_lite || is_38_flash_non_lite {
        return Some(GeminiThinkingConfig::Budget { thinking_budget: 0 });
    }
    None
}

fn first_text(response: &GeminiResponse) -> Option<String> {
    let candidate = response.candidates.first()?;
    let content = candidate.content.as_ref()?;
    let joined: String = content
        .parts
        .iter()
        .filter(|p| !p.thought)
        .filter_map(|p| p.text.as_deref())
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// Normalise a schemars-generated JSON Schema into the Gemini-supported
/// OpenAPI 3 subset.
///
/// Gemini's `responseSchema` rejects Draft-2020-12 specifics: `$schema`,
/// `$defs` / `definitions`, `$ref`, `additionalProperties`, `oneOf`,
/// `allOf`, `const`, and assorted metadata. We inline all `$ref`s out
/// of `$defs` / `definitions`, rewrite `oneOf` / `const` into Gemini's
/// supported subset (string-constant `oneOf` unions collapse to
/// `type: "string"` + `enum`, general `oneOf` rewrites to `anyOf`, and
/// string `const` becomes a single-value `enum`), then recursively strip
/// the remaining keywords Gemini won't accept. `anyOf` is preserved (the
/// only composition keyword Gemini accepts).
///
/// Finally we normalise `type` *arrays* (schemars emits `["string",
/// "null"]` for `Option<T>`) into a single `type` plus `nullable: true`,
/// which is the shape Gemini's OpenAPI-3 subset expects — see
/// [`normalize_nullable_types`].
///
/// # Errors
/// Returns [`LlmError::Schema`] if a `$ref` can't be resolved or the
/// schema's reference graph exceeds a safety depth (16).
pub fn prepare_schema_for_gemini(mut schema: serde_json::Value) -> LlmResult<serde_json::Value> {
    let defs = extract_defs(&mut schema);
    inline_refs(&mut schema, &defs, 0)?;
    rewrite_one_of_and_const(&mut schema);
    strip_unsupported(&mut schema);
    normalize_nullable_types(&mut schema);
    Ok(schema)
}

fn extract_defs(schema: &mut serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    let mut defs = serde_json::Map::new();
    let Some(obj) = schema.as_object_mut() else {
        return defs;
    };
    if let Some(serde_json::Value::Object(d)) = obj.remove("$defs") {
        for (k, v) in d {
            defs.insert(k, v);
        }
    }
    if let Some(serde_json::Value::Object(d)) = obj.remove("definitions") {
        for (k, v) in d {
            defs.insert(k, v);
        }
    }
    defs
}

const MAX_REF_DEPTH: usize = 16;

/// JSON Schema keywords whose values are maps of `(user/def name -> subschema)`,
/// not schema nodes themselves. Walkers must descend into each map value rather
/// than transforming the container object as if its keys were schema keywords.
const SCHEMA_MAP_KEYS: &[&str] = &[
    "properties",
    "$defs",
    "definitions",
    "patternProperties",
    "dependentSchemas",
    "dependencies",
];

/// JSON Schema keywords whose values are literal JSON data or non-schema maps
/// rather than subschemas.
const LITERAL_VALUE_KEYS: &[&str] = &[
    "$vocabulary",
    "const",
    "default",
    "dependentRequired",
    "enum",
    "examples",
];

fn for_each_child_schema_mut<E>(
    map: &mut serde_json::Map<String, serde_json::Value>,
    mut visit: impl FnMut(&mut serde_json::Value) -> Result<(), E>,
) -> Result<(), E> {
    for (k, v) in map.iter_mut() {
        if LITERAL_VALUE_KEYS.contains(&k.as_str()) {
            continue;
        }
        if SCHEMA_MAP_KEYS.contains(&k.as_str()) {
            if let Some(entries) = v.as_object_mut() {
                for subschema in entries.values_mut() {
                    visit(subschema)?;
                }
            }
        } else {
            visit(v)?;
        }
    }
    Ok(())
}

fn inline_refs(
    value: &mut serde_json::Value,
    defs: &serde_json::Map<String, serde_json::Value>,
    depth: usize,
) -> LlmResult<()> {
    if depth > MAX_REF_DEPTH {
        return Err(LlmError::Schema(
            "recursive $ref depth exceeded while preparing gemini schema".into(),
        ));
    }
    match value {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::String(reference)) = map.get("$ref").cloned() {
                let name = reference.rsplit('/').next().unwrap_or_default();
                let mut resolved = defs.get(name).cloned().ok_or_else(|| {
                    LlmError::Schema(format!("gemini: unresolved $ref {reference}"))
                })?;
                inline_refs(&mut resolved, defs, depth + 1)?;
                *value = resolved;
                return Ok(());
            }
            // Only a followed `$ref` counts: plain nesting cannot recurse.
            for_each_child_schema_mut(map, |v| inline_refs(v, defs, depth))?;
        }
        serde_json::Value::Array(items) => {
            for v in items {
                inline_refs(v, defs, depth)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Keys that only annotate a JSON Schema branch and impose no validation
/// constraint (plus `const`/`enum`/`type` handled explicitly by the string-enum
/// collapser).
const STRING_ENUM_BRANCH_KEYS: &[&str] = &[
    "const",
    "enum",
    "type",
    "description",
    "title",
    "$comment",
    "default",
    "examples",
    "readOnly",
    "writeOnly",
];

fn push_unique_string(values: &mut Vec<serde_json::Value>, s: &str) {
    if !values.iter().any(|v| v.as_str() == Some(s)) {
        values.push(serde_json::Value::String(s.to_owned()));
    }
}

fn extract_string_const_enum(
    branches: &[serde_json::Value],
) -> Option<(Vec<serde_json::Value>, bool)> {
    let mut values = Vec::with_capacity(branches.len());
    let mut nullable = false;

    for branch in branches {
        let obj = branch.as_object()?;
        if !obj
            .keys()
            .all(|k| STRING_ENUM_BRANCH_KEYS.contains(&k.as_str()))
        {
            return None;
        }
        match (obj.get("const"), obj.get("enum")) {
            (Some(_), Some(_)) => return None,
            (Some(serde_json::Value::String(s)), None) => {
                if let Some(ty) = obj.get("type")
                    && ty.as_str() != Some("string")
                {
                    return None;
                }
                push_unique_string(&mut values, s);
            }
            (Some(serde_json::Value::Null), None) => {
                if let Some(ty) = obj.get("type")
                    && ty.as_str() != Some("null")
                {
                    return None;
                }
                nullable = true;
            }
            (Some(_), None) => return None,
            (None, Some(serde_json::Value::Array(items))) if !items.is_empty() => {
                if let Some(ty) = obj.get("type")
                    && ty.as_str() != Some("string")
                {
                    return None;
                }
                for item in items {
                    let s = item.as_str()?;
                    push_unique_string(&mut values, s);
                }
            }
            (None, Some(_)) => return None,
            (None, None) => {
                if obj.get("type").and_then(serde_json::Value::as_str) == Some("null") {
                    nullable = true;
                } else {
                    return None;
                }
            }
        }
    }

    if values.is_empty() {
        return None;
    }
    Some((values, nullable))
}

fn json_value_schema_type(value: &serde_json::Value) -> Option<&'static str> {
    match value {
        serde_json::Value::Bool(_) => Some("boolean"),
        serde_json::Value::Number(n) => Some(if n.is_i64() || n.is_u64() {
            "integer"
        } else {
            "number"
        }),
        serde_json::Value::Array(_) => Some("array"),
        serde_json::Value::Object(_) => Some("object"),
        serde_json::Value::String(_) => Some("string"),
        serde_json::Value::Null => None,
    }
}

/// Convert `oneOf` and `const` (rejected by Gemini's OpenAPI-3 subset) into
/// `enum` / `anyOf` before unsupported keywords are stripped.
///
/// `schemars` 1.x emits `oneOf` of `{"type": "string", "const": "..."}` entries
/// for Rust unit enums whose variants carry doc comments (such as `Tier`,
/// `PageKind`, and `SlotKind`). Without this pass, `strip_unsupported` deletes
/// both `oneOf` and `const` and leaves an empty untyped schema object.
fn rewrite_one_of_and_const(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::Array(branches)) = map.remove("oneOf") {
                if let Some((enum_values, nullable)) = extract_string_const_enum(&branches) {
                    if !map.contains_key("anyOf") {
                        map.insert("type".into(), serde_json::Value::String("string".into()));
                        map.insert("enum".into(), serde_json::Value::Array(enum_values));
                        if nullable {
                            map.insert("nullable".into(), serde_json::Value::Bool(true));
                        }
                    }
                } else if !branches.is_empty() && !map.contains_key("anyOf") {
                    map.insert("anyOf".into(), serde_json::Value::Array(branches));
                }
            }

            if let Some(const_val) = map.remove("const") {
                match const_val {
                    serde_json::Value::String(s) => {
                        map.insert("type".into(), serde_json::Value::String("string".into()));
                        map.entry("enum".to_string()).or_insert_with(|| {
                            serde_json::Value::Array(vec![serde_json::Value::String(s)])
                        });
                    }
                    serde_json::Value::Null => {
                        map.remove("type");
                        map.insert("nullable".into(), serde_json::Value::Bool(true));
                    }
                    other => {
                        // Gemini's OpenAPI-3 Schema.enum only accepts string values;
                        // preserve a compatible scalar type or infer from the literal,
                        // overwriting array/`"null"` types that would mis-normalize.
                        if let Some(inferred) = json_value_schema_type(&other) {
                            let keep_existing = map
                                .get("type")
                                .and_then(serde_json::Value::as_str)
                                .is_some_and(|t| t != "null");
                            if !keep_existing {
                                map.insert(
                                    "type".into(),
                                    serde_json::Value::String(inferred.into()),
                                );
                            }
                        }
                    }
                }
            }

            let _ = for_each_child_schema_mut(map, |v| -> Result<(), std::convert::Infallible> {
                rewrite_one_of_and_const(v);
                Ok(())
            });
        }
        serde_json::Value::Array(items) => {
            for v in items {
                rewrite_one_of_and_const(v);
            }
        }
        _ => {}
    }
}

const UNSUPPORTED_KEYS: &[&str] = &[
    "$schema",
    "$id",
    "$comment",
    "$defs",
    "definitions",
    "additionalProperties",
    "unevaluatedProperties",
    "allOf",
    "oneOf",
    "const",
    "default",
    "examples",
    "patternProperties",
    "readOnly",
    "writeOnly",
];

fn strip_unsupported(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for k in UNSUPPORTED_KEYS {
                map.remove(*k);
            }
            let _ = for_each_child_schema_mut(map, |v| -> Result<(), std::convert::Infallible> {
                strip_unsupported(v);
                Ok(())
            });
        }
        serde_json::Value::Array(items) => {
            for v in items {
                strip_unsupported(v);
            }
        }
        _ => {}
    }
}

fn is_pure_null_branch(value: &serde_json::Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let is_null_type = obj.get("type").and_then(serde_json::Value::as_str) == Some("null");
    let is_null_only =
        !obj.contains_key("type") && obj.get("nullable") == Some(&serde_json::Value::Bool(true));
    if !is_null_type && !is_null_only {
        return false;
    }
    obj.keys()
        .all(|k| matches!(k.as_str(), "type" | "nullable" | "description" | "title"))
}

/// Rewrite JSON-Schema `type` *arrays*, scalar `"type": "null"`, and nullable
/// `anyOf` branches into the OpenAPI-3 `nullable: true` shape Gemini requires.
///
/// schemars encodes `Option<String>` as `type: ["string", "null"]` and
/// `Option<Enum>` / `Option<Struct>` as `anyOf: [<schema>, {"type": "null"}]`.
/// Gemini's `responseSchema` only accepts a single non-null `type` string plus
/// `nullable: true`.
fn normalize_nullable_types(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            let _ = for_each_child_schema_mut(map, |v| -> Result<(), std::convert::Infallible> {
                normalize_nullable_types(v);
                Ok(())
            });

            match map.get("type").cloned() {
                Some(serde_json::Value::String(s)) if s == "null" => {
                    map.remove("type");
                    map.insert("nullable".into(), serde_json::Value::Bool(true));
                }
                Some(serde_json::Value::Array(variants)) => {
                    let mut non_null: Vec<String> = Vec::new();
                    let mut nullable = false;
                    for variant in &variants {
                        match variant.as_str() {
                            Some("null") => nullable = true,
                            Some(other) => non_null.push(other.to_string()),
                            None => {}
                        }
                    }
                    match non_null.as_slice() {
                        [single] => {
                            map.insert("type".into(), serde_json::Value::String(single.clone()));
                        }
                        [] => {
                            map.remove("type");
                        }
                        _ => {
                            map.remove("type");
                            if !map.contains_key("anyOf") {
                                let any_of = non_null
                                    .iter()
                                    .map(|t| serde_json::json!({ "type": t }))
                                    .collect();
                                map.insert("anyOf".into(), serde_json::Value::Array(any_of));
                            }
                        }
                    }
                    if nullable {
                        map.insert("nullable".into(), serde_json::Value::Bool(true));
                    }
                }
                _ => {}
            }

            if let Some(serde_json::Value::Array(branches)) = map.get("anyOf")
                && branches.iter().any(is_pure_null_branch)
            {
                let Some(serde_json::Value::Array(branches)) = map.remove("anyOf") else {
                    return;
                };
                let mut remaining: Vec<serde_json::Value> = branches
                    .into_iter()
                    .filter(|b| !is_pure_null_branch(b))
                    .collect();
                map.insert("nullable".into(), serde_json::Value::Bool(true));
                match remaining.len() {
                    0 => {}
                    1 if map
                        .keys()
                        .all(|k| matches!(k.as_str(), "nullable" | "description" | "title"))
                        && remaining[0].is_object() =>
                    {
                        if let Some(serde_json::Value::Object(single)) = remaining.pop() {
                            for (k, v) in single {
                                map.entry(k).or_insert(v);
                            }
                        }
                        map.insert("nullable".into(), serde_json::Value::Bool(true));
                    }
                    _ => {
                        map.insert("anyOf".into(), serde_json::Value::Array(remaining));
                    }
                }
            }
        }
        serde_json::Value::Array(items) => {
            for v in items {
                normalize_nullable_types(v);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prepare_schema_inlines_defs_and_strips_metadata() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "ConsolidatedBatch",
            "type": "object",
            "properties": {
                "updates": {
                    "type": "array",
                    "items": { "$ref": "#/$defs/Update" }
                }
            },
            "required": ["updates"],
            "additionalProperties": false,
            "$defs": {
                "Update": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"],
                    "additionalProperties": false
                }
            }
        });
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        let obj = prepared.as_object().unwrap();
        assert!(!obj.contains_key("$schema"));
        assert!(!obj.contains_key("$defs"));
        assert!(!obj.contains_key("additionalProperties"));
        let item = obj
            .get("properties")
            .unwrap()
            .get("updates")
            .unwrap()
            .get("items")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(item.get("type").unwrap(), "object");
        assert!(!item.contains_key("additionalProperties"));
        assert_eq!(
            item.get("properties").unwrap().get("path").unwrap(),
            &json!({"type": "string"})
        );
    }

    #[test]
    fn prepare_schema_rejects_unresolved_ref() {
        let schema = json!({ "$ref": "#/$defs/Missing" });
        let err = prepare_schema_for_gemini(schema).unwrap_err();
        assert!(matches!(err, LlmError::Schema(_)));
    }

    #[test]
    fn prepare_schema_accepts_deep_nesting_without_refs() {
        let mut schema = json!({ "type": "string" });
        for _ in 0..12 {
            schema = json!({ "type": "object", "properties": { "child": schema } });
        }
        let prepared = prepare_schema_for_gemini(schema.clone()).unwrap();
        assert_eq!(prepared, schema);
    }

    #[test]
    fn prepare_schema_rejects_recursive_refs() {
        let schema = json!({
            "$ref": "#/$defs/Node",
            "$defs": { "Node": {
                "type": "object",
                "properties": {
                    "left": { "$ref": "#/$defs/Node" },
                    "right": { "$ref": "#/$defs/Node" }
                }
            }}
        });
        let err = prepare_schema_for_gemini(schema).unwrap_err();
        assert!(matches!(err, LlmError::Schema(_)));
    }

    #[test]
    fn prepare_schema_passes_plain_object_through() {
        let schema = json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name"]
        });
        let prepared = prepare_schema_for_gemini(schema.clone()).unwrap();
        assert_eq!(prepared, schema);
    }

    #[test]
    fn prepare_schema_preserves_any_of() {
        let schema = json!({
            "anyOf": [
                { "type": "string" },
                { "type": "integer" }
            ]
        });
        let prepared = prepare_schema_for_gemini(schema.clone()).unwrap();
        assert_eq!(prepared, schema);
    }

    #[test]
    fn prepare_schema_collapses_nullable_type_array() {
        // schemars emits `["string", "null"]` for `Option<String>`; Gemini
        // rejects the array and wants `type: "string", nullable: true`.
        let schema = json!({
            "type": "object",
            "properties": {
                "title": { "type": ["string", "null"] },
                "count": { "type": "integer" }
            },
            "required": ["title"]
        });
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        let title = prepared.pointer("/properties/title").unwrap();
        assert_eq!(title.get("type").unwrap(), &json!("string"));
        assert_eq!(title.get("nullable").unwrap(), &json!(true));
        // non-nullable siblings are untouched.
        let count = prepared.pointer("/properties/count").unwrap();
        assert_eq!(count, &json!({ "type": "integer" }));
    }

    #[test]
    fn prepare_schema_collapses_nested_nullable_in_array_items() {
        let schema = json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": { "note": { "type": ["string", "null"] } }
            }
        });
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        let note = prepared.pointer("/items/properties/note").unwrap();
        assert_eq!(note.get("type").unwrap(), &json!("string"));
        assert_eq!(note.get("nullable").unwrap(), &json!(true));
    }

    #[test]
    fn prepare_schema_multi_type_union_becomes_any_of() {
        let schema = json!({ "type": ["string", "integer", "null"] });
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        assert!(prepared.get("type").is_none());
        assert_eq!(prepared.get("nullable").unwrap(), &json!(true));
        let any_of = prepared.get("anyOf").unwrap().as_array().unwrap();
        assert_eq!(
            any_of,
            &vec![json!({ "type": "string" }), json!({ "type": "integer" })]
        );
    }

    #[test]
    fn prepare_schema_null_only_type_array_drops_type_keeps_nullable() {
        let schema = json!({ "type": ["null"] });
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        assert!(prepared.get("type").is_none());
        assert!(prepared.get("anyOf").is_none());
        assert_eq!(prepared.get("nullable").unwrap(), &json!(true));
    }

    #[test]
    fn prepare_schema_collapses_schemars_doc_commented_enum_one_of_to_string_enum() {
        let schema = serde_json::to_value(schemars::schema_for!(ai_memory_core::Tier)).unwrap();
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        let obj = prepared.as_object().unwrap();
        assert_eq!(obj.get("type"), Some(&json!("string")), "{prepared}");
        assert_eq!(
            obj.get("enum"),
            Some(&json!(["working", "episodic", "semantic", "procedural"])),
            "{prepared}"
        );
        assert!(obj.get("oneOf").is_none(), "{prepared}");
        assert!(obj.get("const").is_none(), "{prepared}");
        assert!(obj.contains_key("description"), "{prepared}");
    }

    #[test]
    fn prepare_schema_collapses_nullable_string_const_one_of() {
        let schema = json!({
            "description": "Optional tier",
            "oneOf": [
                { "type": "string", "const": "working", "description": "Short-lived" },
                { "type": "string", "const": "semantic" },
                { "type": "null" }
            ]
        });
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        assert_eq!(
            prepared,
            json!({
                "description": "Optional tier",
                "type": "string",
                "enum": ["working", "semantic"],
                "nullable": true
            })
        );
    }

    #[test]
    fn prepare_schema_rewrites_general_one_of_to_any_of_and_string_const_to_enum() {
        let schema = json!({
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "action": { "const": "create" },
                        "path": { "type": "string" }
                    },
                    "required": ["action", "path"]
                },
                {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "const": "delete" }
                    },
                    "required": ["action"]
                }
            ]
        });
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        assert!(prepared.get("oneOf").is_none(), "{prepared}");
        let any_of = prepared.get("anyOf").and_then(|v| v.as_array()).unwrap();
        assert_eq!(any_of.len(), 2);
        assert_eq!(
            any_of[0].pointer("/properties/action"),
            Some(&json!({ "type": "string", "enum": ["create"] }))
        );
        assert_eq!(
            any_of[1].pointer("/properties/action"),
            Some(&json!({ "type": "string", "enum": ["delete"] }))
        );
    }

    #[test]
    fn prepare_schema_drops_non_string_const_without_emitting_non_string_enum() {
        let schema = json!({
            "type": "object",
            "properties": {
                "version": { "type": "integer", "const": 2 },
                "flag": { "const": true }
            }
        });
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        assert_eq!(
            prepared.pointer("/properties/version"),
            Some(&json!({ "type": "integer" }))
        );
        assert_eq!(
            prepared.pointer("/properties/flag"),
            Some(&json!({ "type": "boolean" }))
        );
    }

    #[test]
    fn prepare_schema_collapses_schemars_option_tier_to_nullable_string_enum() {
        let schema =
            serde_json::to_value(schemars::schema_for!(Option<ai_memory_core::Tier>)).unwrap();
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        let obj = prepared.as_object().unwrap();
        assert_eq!(obj.get("type"), Some(&json!("string")), "{prepared}");
        assert_eq!(
            obj.get("enum"),
            Some(&json!(["working", "episodic", "semantic", "procedural"])),
            "{prepared}"
        );
        assert_eq!(obj.get("nullable"), Some(&json!(true)), "{prepared}");
        assert!(obj.get("anyOf").is_none(), "{prepared}");
        assert!(obj.get("oneOf").is_none(), "{prepared}");
        assert!(obj.get("const").is_none(), "{prepared}");
    }

    #[test]
    fn prepare_schema_const_overrides_conflicting_type_arrays_and_preserves_one_of_over_type_union()
    {
        let schema = json!({
            "type": "object",
            "properties": {
                "str_const_with_nullable_type": { "type": ["string", "null"], "const": "foo" },
                "str_const_with_multi_type": { "type": ["string", "integer"], "const": "bar" },
                "int_const_with_nullable_type": { "type": ["integer", "null"], "const": 2 },
                "null_const_with_nullable_type": { "type": ["string", "null"], "const": null },
                "null_only_one_of": { "oneOf": [{ "type": "null" }] },
                "typed_one_of": {
                    "type": ["string", "integer"],
                    "oneOf": [
                        { "type": "string", "minLength": 1 },
                        { "type": "integer", "minimum": 0 }
                    ]
                }
            }
        });
        let prepared = prepare_schema_for_gemini(schema).unwrap();
        assert_eq!(
            prepared.pointer("/properties/str_const_with_nullable_type"),
            Some(&json!({ "type": "string", "enum": ["foo"] }))
        );
        assert_eq!(
            prepared.pointer("/properties/str_const_with_multi_type"),
            Some(&json!({ "type": "string", "enum": ["bar"] }))
        );
        assert_eq!(
            prepared.pointer("/properties/int_const_with_nullable_type"),
            Some(&json!({ "type": "integer" }))
        );
        assert_eq!(
            prepared.pointer("/properties/null_const_with_nullable_type"),
            Some(&json!({ "nullable": true }))
        );
        assert_eq!(
            prepared.pointer("/properties/null_only_one_of"),
            Some(&json!({ "nullable": true }))
        );
        assert_eq!(
            prepared.pointer("/properties/typed_one_of"),
            Some(&json!({
                "anyOf": [
                    { "type": "string", "minLength": 1 },
                    { "type": "integer", "minimum": 0 }
                ]
            }))
        );
    }

    fn assert_thinking_budget_disabled(model: &str) {
        let provider = GeminiProvider::new(SecretString::from("test-key"), model).unwrap();
        let request = ChatRequest::user_prompt("emit json");
        let body = serde_json::to_value(provider.build_request(&request, None)).unwrap();
        assert_eq!(
            body.pointer("/generationConfig/thinkingConfig/thinkingBudget"),
            Some(&json!(0))
        );
    }

    #[test]
    fn build_request_disables_default_thinking_for_25_flash() {
        assert_thinking_budget_disabled("gemini-2.5-flash");
    }

    #[test]
    fn build_request_disables_default_thinking_for_35_flash() {
        assert_thinking_budget_disabled("gemini-3.5-flash");
    }

    #[test]
    fn build_request_disables_default_thinking_for_38_flash() {
        assert_thinking_budget_disabled("gemini-3.8-flash");
    }

    /// 3.8 Flash-Lite has not been verified against the live API, so it keeps
    /// the conservative 3.5-lite behaviour: omit the field rather than risk an
    /// HTTP 400 on every call.
    #[test]
    fn build_request_omits_thinking_config_for_38_flash_lite() {
        let lite =
            GeminiProvider::new(SecretString::from("test-key"), "gemini-3.8-flash-lite").unwrap();
        let body =
            serde_json::to_value(lite.build_request(&ChatRequest::user_prompt("x"), None)).unwrap();
        assert!(
            body["generationConfig"].get("thinkingConfig").is_none(),
            "{body}"
        );
    }

    /// `gemini-3.5-flash-lite` rejects `thinkingConfig` with HTTP 400 while
    /// `gemini-2.5-flash-lite` accepts it — verified against the live API.
    /// The substring match must therefore split the two, or every call on
    /// 3.5-lite fails.
    #[test]
    fn build_request_omits_thinking_config_for_35_flash_lite_only() {
        let lite =
            GeminiProvider::new(SecretString::from("test-key"), "gemini-3.5-flash-lite").unwrap();
        let body =
            serde_json::to_value(lite.build_request(&ChatRequest::user_prompt("x"), None)).unwrap();
        assert!(
            body["generationConfig"].get("thinkingConfig").is_none(),
            "3.5-flash-lite rejects thinkingConfig (HTTP 400); it must be omitted: {body}"
        );

        // 2.5-flash-lite accepts it, and stripping it there would let hidden
        // thought tokens truncate strict JSON. Behaviour must not change.
        assert_thinking_budget_disabled("gemini-2.5-flash-lite");
    }

    #[test]
    fn build_request_omits_thinking_config_for_non_flash_models() {
        let provider =
            GeminiProvider::new(SecretString::from("test-key"), "gemini-2.5-pro").unwrap();
        let request = ChatRequest::user_prompt("emit json");
        let body = serde_json::to_value(provider.build_request(&request, None)).unwrap();
        assert!(body.pointer("/generationConfig/thinkingConfig").is_none());
    }

    #[test]
    fn build_request_omits_thinking_config_for_gemini_4_when_effort_is_unset() {
        for model in [
            "gemini-4-hydrogen",
            "gemini-4-neon",
            "gemini-4-carbon",
            "gemini-4-argon",
        ] {
            let provider = GeminiProvider::new(SecretString::from("test-key"), model).unwrap();
            let body =
                serde_json::to_value(provider.build_request(&ChatRequest::user_prompt("x"), None))
                    .unwrap();
            assert!(
                body.pointer("/generationConfig/thinkingConfig").is_none(),
                "{model}: {body}"
            );
        }
    }

    fn request_thinking_config(model: &str, effort: ReasoningEffort) -> Option<serde_json::Value> {
        let provider = GeminiProvider::new(SecretString::from("test-key"), model)
            .unwrap()
            .with_reasoning_effort(Some(effort));
        let body =
            serde_json::to_value(provider.build_request(&ChatRequest::user_prompt("x"), None))
                .unwrap();
        let config = body.pointer("/generationConfig/thinkingConfig").cloned();
        if let Some(obj) = config.as_ref().and_then(serde_json::Value::as_object) {
            // Gemini rejects requests that send both fields together.
            assert!(
                !(obj.contains_key("thinkingLevel") && obj.contains_key("thinkingBudget")),
                "{model} {effort:?}: {body}"
            );
        }
        config
    }

    #[rstest::rstest]
    #[case::none("gemini-4-hydrogen", ReasoningEffort::None, "LOW")]
    #[case::minimal("gemini-4-hydrogen", ReasoningEffort::Minimal, "LOW")]
    #[case::low("gemini-4-hydrogen", ReasoningEffort::Low, "LOW")]
    #[case::medium("gemini-4-hydrogen", ReasoningEffort::Medium, "MEDIUM")]
    #[case::high("gemini-4-hydrogen", ReasoningEffort::High, "HIGH")]
    #[case::xhigh("gemini-4-hydrogen", ReasoningEffort::XHigh, "XHIGH")]
    #[case::max("gemini-4-hydrogen", ReasoningEffort::Max, "XHIGH")]
    #[case::ultra("gemini-4-hydrogen", ReasoningEffort::Ultra, "XHIGH")]
    #[case::persistent("gemini-4-hydrogen", ReasoningEffort::Persistent, "XHIGH")]
    #[case::neon_xhigh("gemini-4-neon", ReasoningEffort::XHigh, "XHIGH")]
    #[case::neon_cyber_low("gemini-4-neon-cyber", ReasoningEffort::None, "LOW")]
    #[case::qualified_path(
        "publishers/google/models/gemini-4-hydrogen",
        ReasoningEffort::Low,
        "LOW"
    )]
    #[case::carbon_minimal("gemini-4-carbon", ReasoningEffort::Minimal, "LOW")]
    #[case::carbon_xhigh_clamps("gemini-4-carbon", ReasoningEffort::XHigh, "HIGH")]
    #[case::argon_max_clamps("gemini-4-argon", ReasoningEffort::Max, "HIGH")]
    #[case::flash_38_medium("gemini-3.8-flash", ReasoningEffort::Medium, "MEDIUM")]
    #[case::flash_38_xhigh_clamps("gemini-3.8-flash", ReasoningEffort::XHigh, "HIGH")]
    #[case::flash_37_low("gemini-3.7-flash", ReasoningEffort::Low, "LOW")]
    #[case::pro_31_minimal_clamps("gemini-3.1-pro-preview", ReasoningEffort::Minimal, "LOW")]
    #[case::pro_31_xhigh_clamps("gemini-3.1-pro-preview", ReasoningEffort::XHigh, "HIGH")]
    #[case::flash_36_minimal("gemini-3.6-flash", ReasoningEffort::Minimal, "MINIMAL")]
    #[case::flash_35_high("gemini-3.5-flash", ReasoningEffort::High, "HIGH")]
    #[case::flash_35_lite_minimal("gemini-3.5-flash-lite", ReasoningEffort::Minimal, "MINIMAL")]
    #[case::flash_35_lite_low("gemini-3.5-flash-lite", ReasoningEffort::Low, "LOW")]
    #[case::flash_31_lite_none("gemini-3.1-flash-lite", ReasoningEffort::None, "MINIMAL")]
    #[case::flash_3_minimal("gemini-3-flash-preview", ReasoningEffort::Minimal, "MINIMAL")]
    #[case::pro_3_low("gemini-3-pro-preview", ReasoningEffort::Minimal, "LOW")]
    #[case::pro_3_medium_clamps("gemini-3-pro-preview", ReasoningEffort::Medium, "HIGH")]
    #[case::pro_3_xhigh_clamps("gemini-3-pro-preview", ReasoningEffort::XHigh, "HIGH")]
    fn reasoning_effort_maps_to_thinking_level_on_gemini_3_and_4(
        #[case] model: &str,
        #[case] effort: ReasoningEffort,
        #[case] expected: &str,
    ) {
        let config = request_thinking_config(model, effort).expect("thinkingConfig present");
        assert_eq!(
            config,
            json!({ "thinkingLevel": expected }),
            "{model} {effort:?}"
        );
    }

    #[rstest::rstest]
    #[case::flash_none("gemini-2.5-flash", ReasoningEffort::None, 0)]
    #[case::flash_lite_none("gemini-2.5-flash-lite", ReasoningEffort::None, 0)]
    #[case::flash_minimal("gemini-2.5-flash", ReasoningEffort::Minimal, 1_024)]
    #[case::flash_low("gemini-2.5-flash", ReasoningEffort::Low, 1_024)]
    #[case::flash_medium("gemini-2.5-flash", ReasoningEffort::Medium, 8_192)]
    #[case::flash_high("gemini-2.5-flash", ReasoningEffort::High, 24_576)]
    #[case::flash_xhigh_clamps("gemini-2.5-flash", ReasoningEffort::XHigh, 24_576)]
    #[case::pro_none_cannot_disable("gemini-2.5-pro", ReasoningEffort::None, 1_024)]
    // The Flash models whose unset default disables thinking keep it off.
    #[case::flash_35_none_keeps_default("gemini-3.5-flash", ReasoningEffort::None, 0)]
    #[case::flash_38_none_keeps_default("gemini-3.8-flash", ReasoningEffort::None, 0)]
    #[case::pro_medium("gemini-2.5-pro", ReasoningEffort::Medium, 8_192)]
    #[case::pro_max_clamps("gemini-2.5-pro", ReasoningEffort::Max, 24_576)]
    fn reasoning_effort_maps_to_thinking_budget_on_gemini_25(
        #[case] model: &str,
        #[case] effort: ReasoningEffort,
        #[case] expected: i32,
    ) {
        let config = request_thinking_config(model, effort).expect("thinkingConfig present");
        assert_eq!(
            config,
            json!({ "thinkingBudget": expected }),
            "{model} {effort:?}"
        );
    }

    #[test]
    fn reasoning_effort_omits_thinking_config_for_unsupported_or_unverified_models() {
        for model in [
            "gemini-2.0-flash",
            "gemini-1.5-pro",
            "gemini-3.8-flash-lite",
            "gemini-2.5-flash-image",
            "gemini-3-pro-image-preview",
            "gemini-3.1-flash-image",
            "gemini-4-live",
            "gemini-2.5-flash-native-audio-preview",
            "custom-model",
        ] {
            for effort in [
                ReasoningEffort::None,
                ReasoningEffort::Low,
                ReasoningEffort::High,
            ] {
                assert!(
                    request_thinking_config(model, effort).is_none(),
                    "{model} {effort:?} must omit thinkingConfig"
                );
            }
        }
    }

    #[test]
    fn first_text_skips_thought_parts() {
        let response: GeminiResponse = serde_json::from_value(json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "internal reasoning", "thought": true },
                        { "text": "{\"ok\":true}" }
                    ]
                }
            }]
        }))
        .unwrap();
        assert_eq!(first_text(&response).as_deref(), Some("{\"ok\":true}"));
    }

    #[test]
    fn prepare_schema_for_gemini_preserves_properties_named_after_schema_keywords() {
        let schema = json!({
            "type": "object",
            "default": { "$ref": "#/not/a/real/ref" },
            "dependentRequired": {
                "default": ["name"],
                "oneOf": ["name"],
                "const": ["name"],
                "type": ["name"]
            },
            "properties": {
                "name": { "type": "string" },
                "default": { "type": "string", "default": "fallback" },
                "examples": { "type": "array", "items": { "type": "string" } },
                "const": { "type": "boolean" },
                "oneOf": { "type": ["string", "null"] },
                "$ref": { "type": "string" }
            },
            "required": ["name", "default", "examples", "const", "oneOf", "$ref"]
        });

        let prepared = prepare_schema_for_gemini(schema).expect("prepare succeeds");
        assert_eq!(
            prepared.get("dependentRequired"),
            Some(&json!({
                "default": ["name"],
                "oneOf": ["name"],
                "const": ["name"],
                "type": ["name"]
            }))
        );
        let props = prepared
            .get("properties")
            .and_then(|v| v.as_object())
            .expect("properties object preserved");

        assert_eq!(props.len(), 6, "unexpected properties map: {props:?}");
        assert_eq!(props.get("name"), Some(&json!({ "type": "string" })));
        assert_eq!(props.get("default"), Some(&json!({ "type": "string" })));
        assert_eq!(
            props.get("examples"),
            Some(&json!({ "type": "array", "items": { "type": "string" } }))
        );
        assert_eq!(props.get("const"), Some(&json!({ "type": "boolean" })));
        assert_eq!(
            props.get("oneOf"),
            Some(&json!({ "type": "string", "nullable": true }))
        );
        assert_eq!(props.get("$ref"), Some(&json!({ "type": "string" })));
        assert!(
            !props.contains_key("type"),
            "must not inject synthetic schema keys into properties map: {props:?}"
        );
    }
}
