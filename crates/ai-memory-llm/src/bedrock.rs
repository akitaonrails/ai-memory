//! Amazon Bedrock Converse API client, authenticated with a Bedrock API key.
//!
//! Converse is the one request shape `bedrock-runtime` accepts for every chat
//! model it serves (Claude, Nova, Llama, Mistral, …), so a single client covers
//! the catalogue. The key is sent as `Authorization: Bearer`, which needs no
//! SigV4 signing and so no AWS SDK.
//! <https://docs.aws.amazon.com/bedrock/latest/userguide/api-keys-use.html>
//! <https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Converse.html>

use std::time::Duration;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::anthropic::{claude_rejects_forced_tool_choice, claude_rejects_temperature};
use crate::error::{LlmError, LlmResult};
use crate::openai_compat::{first_json_object, strip_reasoning_blocks};
use crate::provider::LlmProvider;
use crate::response::{provider_error, response_json_limited};
use crate::types::{
    ChatRequest, ChatResponse, ExtraHeaders, LlmOperationId, StructuredResponse, Usage,
};

/// Model used when `AI_MEMORY_LLM_MODEL` is unset: GPT-6 Luna through its
/// global cross-region inference profile, OpenAI's low-cost model for
/// high-volume work, at $0.10 / $0.50 per million input / output tokens. It
/// serves Converse on `bedrock-runtime` only through an inference profile, and
/// the global one is callable from every commercial region; GovCloud needs an
/// explicit `us-gov.` model.
/// <https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-openai-gpt-6-luna.html>
pub const DEFAULT_MODEL: &str = "global.openai.gpt-6-luna";

/// Name of the single tool the structured path asks the model to call.
const RESULT_TOOL: &str = "result";

/// `https://bedrock-runtime.<region>.amazonaws.com` for an AWS region.
///
/// The region becomes part of the host the API key is sent to, so anything
/// but a plain region name (`us-east-1`, `eu-central-2`, `us-gov-west-1`) is
/// refused rather than allowed to move the key to another host.
/// <https://docs.aws.amazon.com/general/latest/gr/bedrock.html>
///
/// # Errors
/// Returns [`LlmError::NotConfigured`] when `region` is not a region name.
pub fn bedrock_runtime_base_url(region: &str) -> LlmResult<String> {
    if !is_aws_region(region) {
        return Err(LlmError::NotConfigured(format!(
            "AWS region {region:?} is not a region name like us-east-1; \
             set AWS_REGION, or llm_base_url for a FIPS or VPC endpoint"
        )));
    }
    Ok(format!("https://bedrock-runtime.{region}.amazonaws.com"))
}

fn is_aws_region(region: &str) -> bool {
    !region.is_empty()
        && region.len() <= 32
        && region.starts_with(|c: char| c.is_ascii_lowercase())
        && !region.ends_with('-')
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Amazon Bedrock provider over the Converse API.
pub struct BedrockProvider {
    client: reqwest::Client,
    api_key: SecretString,
    base_url: String,
    model: String,
    timeout: Duration,
    extra_headers: ExtraHeaders,
}

impl BedrockProvider {
    /// Construct a provider for `model` (a model id, inference profile id
    /// such as `global.anthropic.claude-haiku-5-5`, or ARN) on the
    /// `bedrock-runtime` endpoint at `base_url`.
    ///
    /// # Errors
    /// Returns a `reqwest::Error` if the underlying HTTP client cannot be
    /// built.
    pub fn new(
        api_key: SecretString,
        model: impl Into<String>,
        base_url: impl Into<String>,
    ) -> LlmResult<Self> {
        let client = reqwest::Client::builder()
            .redirect(crate::redirect::same_origin_redirects())
            .build()?;
        Ok(Self {
            client,
            api_key,
            base_url: base_url.into(),
            model: model.into(),
            timeout: Duration::from_secs(crate::DEFAULT_REQUEST_TIMEOUT_SECS),
            extra_headers: ExtraHeaders::default(),
        })
    }

    /// Override the per-request timeout (default
    /// [`crate::DEFAULT_REQUEST_TIMEOUT_SECS`]).
    #[must_use]
    pub fn with_timeout_secs(mut self, secs: u64) -> Self {
        self.timeout = Duration::from_secs(secs);
        self
    }

    /// Attach operator-configured headers to every chat request.
    #[must_use]
    pub fn with_extra_headers(mut self, headers: ExtraHeaders) -> Self {
        self.extra_headers = headers;
        self
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConverseRequest<'a> {
    messages: Vec<ConverseMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    system: Vec<TextBlock<'a>>,
    inference_config: InferenceConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_config: Option<ToolConfig>,
}

#[derive(Debug, Serialize)]
struct ConverseMessage<'a> {
    role: &'a str,
    content: [TextBlock<'a>; 1],
}

#[derive(Debug, Serialize)]
struct TextBlock<'a> {
    text: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InferenceConfig {
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolConfig {
    tools: [Tool; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<ToolChoice>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Tool {
    tool_spec: ToolSpec,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolSpec {
    name: &'static str,
    description: &'static str,
    input_schema: InputSchema,
}

#[derive(Debug, Serialize)]
struct InputSchema {
    json: serde_json::Value,
}

/// `{"tool": {"name": …}}`. `auto` is what an omitted `toolChoice` means.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum ToolChoice {
    Tool { name: &'static str },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConverseResponse {
    output: ConverseOutput,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<ConverseUsage>,
}

#[derive(Debug, Deserialize)]
struct ConverseOutput {
    message: OutputMessage,
}

#[derive(Debug, Deserialize)]
struct OutputMessage {
    #[serde(default)]
    content: Vec<ContentBlock>,
}

/// One member of the `ContentBlock` union. Members this provider does not
/// read (`reasoningContent`, `citationsContent`, …) leave both fields empty
/// instead of failing the parse.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContentBlock {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    tool_use: Option<ToolUseBlock>,
}

#[derive(Debug, Deserialize)]
struct ToolUseBlock {
    input: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConverseUsage {
    input_tokens: u32,
    output_tokens: u32,
}

impl From<ConverseUsage> for Usage {
    fn from(usage: ConverseUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
        }
    }
}

#[async_trait]
impl LlmProvider for BedrockProvider {
    fn name(&self) -> &'static str {
        "bedrock"
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn complete(&self, request: ChatRequest) -> LlmResult<ChatResponse> {
        let response = self.converse(&self.build_request(&request, None)).await?;
        let text = response
            .output
            .message
            .content
            .into_iter()
            .filter_map(|block| block.text)
            .collect::<Vec<_>>()
            .join("\n");
        Ok(ChatResponse {
            text,
            usage: response.usage.map(Usage::from),
            // Converse does not echo the model; report the configured id.
            model: self.model.clone(),
        })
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
        let response = self
            .converse(&self.build_request(&request, Some(schema)))
            .await?;
        // Same rule as the Anthropic provider: a tool input cut at the output
        // budget can still deserialize, so a truncated answer would pass as
        // a complete one. A retry hits the same budget, so it is terminal.
        if response.stop_reason.as_deref() == Some("max_tokens") {
            return Err(LlmError::TruncatedResponse {
                model: self.model.clone(),
                completion_tokens: response.usage.as_ref().map(|usage| usage.output_tokens),
            });
        }
        let usage = response.usage.map(Usage::from);
        let mut text = Vec::new();
        for block in response.output.message.content {
            if let Some(tool_use) = block.tool_use {
                return Ok(StructuredResponse {
                    value: tool_use.input,
                    usage,
                });
            }
            // Under `auto` a model may answer with the JSON in text instead.
            if let Some(part) = block.text {
                text.push(part);
            }
        }
        if let Some(value) = json_object_in(&text.join("\n")) {
            return Ok(StructuredResponse { value, usage });
        }
        Err(LlmError::UnexpectedShape(
            "bedrock response had no toolUse block or JSON object".into(),
        ))
    }
}

/// The JSON object in a text reply, bare, fenced, or set in prose.
fn json_object_in(text: &str) -> Option<serde_json::Value> {
    let cleaned = strip_reasoning_blocks(text);
    serde_json::from_str::<serde_json::Value>(&cleaned)
        .ok()
        .filter(serde_json::Value::is_object)
        .or_else(|| serde_json::from_str(first_json_object(&cleaned)?).ok())
}

impl BedrockProvider {
    fn build_request<'a>(
        &self,
        request: &'a ChatRequest,
        schema: Option<serde_json::Value>,
    ) -> ConverseRequest<'a> {
        let forced = self.forces_result_tool();
        let tool_config = schema.map(|json| ToolConfig {
            tools: [Tool {
                tool_spec: ToolSpec {
                    name: RESULT_TOOL,
                    // Without a forced choice, the description is what asks
                    // for the call.
                    description: if forced {
                        "Emit the structured result."
                    } else {
                        "Emit the structured result. Call this tool once instead of replying in text."
                    },
                    input_schema: InputSchema { json },
                },
            }],
            tool_choice: forced.then_some(ToolChoice::Tool { name: RESULT_TOOL }),
        });
        ConverseRequest {
            messages: request
                .messages
                .iter()
                .map(|message| ConverseMessage {
                    role: message.role.as_str(),
                    content: [TextBlock {
                        text: &message.content,
                    }],
                })
                .collect(),
            system: request
                .system
                .as_deref()
                .map(|text| vec![TextBlock { text }])
                .unwrap_or_default(),
            inference_config: InferenceConfig {
                max_tokens: request.max_tokens,
                temperature: request
                    .temperature
                    .filter(|_| !claude_rejects_temperature(&self.model)),
            },
            tool_config,
        }
    }

    /// Converse accepts `toolChoice.tool` only from Claude and Nova; any
    /// other model answers it with a `ValidationException` rather than
    /// falling back to `auto`, and the Claude models that refuse a forced
    /// choice on the Anthropic API refuse it here too.
    /// <https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_ToolChoice.html>
    fn forces_result_tool(&self) -> bool {
        let model = self.model.to_ascii_lowercase();
        if model.contains("anthropic.claude") {
            !claude_rejects_forced_tool_choice(&model)
        } else {
            model.contains("amazon.nova")
        }
    }

    /// `POST {base}/model/{modelId}/converse`. The model id is one path
    /// segment, so the `/` in an inference-profile ARN is percent-encoded.
    fn converse_url(&self) -> LlmResult<reqwest::Url> {
        let mut url = reqwest::Url::parse(&self.base_url).map_err(|error| {
            LlmError::NotConfigured(format!("bedrock base URL is not a URL: {error}"))
        })?;
        url.path_segments_mut()
            .map_err(|()| LlmError::NotConfigured("bedrock base URL cannot have a path".into()))?
            .pop_if_empty()
            .extend(["model", self.model.as_str(), "converse"]);
        Ok(url)
    }

    async fn converse(&self, body: &ConverseRequest<'_>) -> LlmResult<ConverseResponse> {
        let url = self.converse_url()?;
        debug!(url = %url, "POST bedrock converse");
        let builder = self
            .client
            .post(url)
            .timeout(self.timeout)
            .bearer_auth(self.api_key.expose_secret())
            .header("content-type", "application/json");
        let resp = self.extra_headers.apply(builder).json(body).send().await?;
        if !resp.status().is_success() {
            return Err(provider_error(resp).await);
        }
        response_json_limited(resp).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(model: &str) -> BedrockProvider {
        BedrockProvider::new(
            SecretString::from("test-key"),
            model,
            "https://bedrock-runtime.us-east-1.amazonaws.com",
        )
        .unwrap()
    }

    #[test]
    fn region_names_become_runtime_hosts() {
        assert_eq!(
            bedrock_runtime_base_url("us-east-1").unwrap(),
            "https://bedrock-runtime.us-east-1.amazonaws.com"
        );
        assert_eq!(
            bedrock_runtime_base_url("us-gov-west-1").unwrap(),
            "https://bedrock-runtime.us-gov-west-1.amazonaws.com"
        );
    }

    /// The region is spliced into the host the key goes to.
    #[test]
    fn a_region_that_would_move_the_host_is_refused() {
        for region in [
            "",
            "evil.example/x#",
            "us-east-1.evil.example",
            "US-EAST-1",
            "us-east-1 ",
            "-us-east-1",
            "us-east-1-",
            "us_east_1",
        ] {
            assert!(
                bedrock_runtime_base_url(region).is_err(),
                "region {region:?} must be refused"
            );
        }
    }

    #[test]
    fn the_model_id_is_one_percent_encoded_path_segment() {
        let arn = "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123";
        let url = provider(arn).converse_url().unwrap();
        assert_eq!(
            url.host_str(),
            Some("bedrock-runtime.us-east-1.amazonaws.com")
        );
        assert_eq!(
            url.path(),
            "/model/arn:aws:bedrock:us-east-1:123456789012:application-inference-profile%2Fabc123/converse"
        );
        let url = provider("global.anthropic.claude-haiku-5-5")
            .converse_url()
            .unwrap();
        assert_eq!(
            url.path(),
            "/model/global.anthropic.claude-haiku-5-5/converse"
        );
    }

    #[test]
    fn a_trailing_slash_on_the_base_url_adds_no_empty_segment() {
        let provider = BedrockProvider::new(
            SecretString::from("k"),
            "amazon.nova-lite-v1:0",
            "http://127.0.0.1:9999/",
        )
        .unwrap();
        assert_eq!(
            provider.converse_url().unwrap().as_str(),
            "http://127.0.0.1:9999/model/amazon.nova-lite-v1:0/converse"
        );
    }

    #[test]
    fn tool_choice_is_forced_only_where_converse_accepts_it() {
        assert!(provider("global.anthropic.claude-haiku-5-5").forces_result_tool());
        assert!(provider("us.anthropic.claude-haiku-4-5-20251001-v1:0").forces_result_tool());
        assert!(provider("amazon.nova-pro-v1:0").forces_result_tool());
        assert!(provider("us.amazon.nova-2-lite-v1:0").forces_result_tool());
        // Opus/Sonnet 5.5 400 on a forced choice on every API.
        assert!(!provider("global.anthropic.claude-sonnet-5-5-v1:0").forces_result_tool());
        // Converse rejects `toolChoice.tool` from everyone else.
        assert!(!provider("meta.llama4-maverick-17b-instruct-v1:0").forces_result_tool());
        assert!(!provider("mistral.mistral-large-2407-v1:0").forces_result_tool());
        assert!(!provider(DEFAULT_MODEL).forces_result_tool());
    }

    #[test]
    fn request_body_matches_the_converse_shape() {
        let mut request = ChatRequest::user_prompt("hi");
        request.system = Some("be brief".into());
        request.max_tokens = 64;
        request.temperature = Some(0.5);
        let body =
            serde_json::to_value(provider("amazon.nova-lite-v1:0").build_request(&request, None))
                .unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "messages": [{"role": "user", "content": [{"text": "hi"}]}],
                "system": [{"text": "be brief"}],
                "inferenceConfig": {"maxTokens": 64, "temperature": 0.5},
            })
        );
    }

    #[test]
    fn structured_request_forces_the_result_tool() {
        let request = ChatRequest::user_prompt("hi");
        let schema = serde_json::json!({"type": "object"});
        let body = serde_json::to_value(
            provider("amazon.nova-lite-v1:0").build_request(&request, Some(schema.clone())),
        )
        .unwrap();
        assert_eq!(
            body["toolConfig"],
            serde_json::json!({
                "tools": [{"toolSpec": {
                    "name": "result",
                    "description": "Emit the structured result.",
                    "inputSchema": {"json": schema},
                }}],
                "toolChoice": {"tool": {"name": "result"}},
            })
        );
        let body = serde_json::to_value(
            provider("meta.llama4-maverick-17b-instruct-v1:0")
                .build_request(&request, Some(schema)),
        )
        .unwrap();
        assert!(body["toolConfig"].get("toolChoice").is_none(), "{body}");
    }

    #[test]
    fn newer_claude_drops_temperature() {
        let mut request = ChatRequest::user_prompt("hi");
        request.temperature = Some(0.2);
        let body = serde_json::to_value(
            provider("us.anthropic.claude-opus-4-7-v1:0").build_request(&request, None),
        )
        .unwrap();
        assert!(
            body["inferenceConfig"].get("temperature").is_none(),
            "{body}"
        );
    }
}
