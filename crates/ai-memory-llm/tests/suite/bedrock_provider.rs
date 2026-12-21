//! The Bedrock provider against a mock `bedrock-runtime`: the Converse request
//! it sends, the answers it reads back, and the errors it reports.
//! Request and response shapes follow the Converse reference:
//! <https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Converse.html>

use ai_memory_llm::types::ChatRequest;
use ai_memory_llm::{
    ExtraHeaders, LlmError, LlmProvider, ProviderAuth, ProviderChoice, ProviderConfig,
    build_provider,
};
use secrecy::SecretString;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const NOVA: &str = "amazon.nova-lite-v1:0";
const LLAMA: &str = "meta.llama4-maverick-17b-instruct-v1:0";

fn provider(server: &MockServer, model: &str) -> std::sync::Arc<dyn LlmProvider> {
    build_provider(ProviderConfig {
        provider: ProviderChoice::Bedrock,
        model: model.into(),
        auth: ProviderAuth::required_api_key_from_env(
            "AWS_BEARER_TOKEN_BEDROCK",
            Some(SecretString::from("bedrock-test-key".to_string())),
        ),
        base_url: Some(server.uri()),
        compat_strict: false,
        compat_disable_thinking: false,
        compat_stream: None,
        request_timeout_secs: 5,
        reasoning_effort: None,
        temperature: None,
        extra_headers: ExtraHeaders::parse(["x-gateway: on"]).expect("valid"),
        request_metadata_headers: false,
    })
    .expect("provider builds")
}

fn converse_path(model: &str) -> String {
    format!("/model/{model}/converse")
}

fn reply(content: Value, stop_reason: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "output": {"message": {"role": "assistant", "content": content}},
        "stopReason": stop_reason,
        "usage": {"inputTokens": 7, "outputTokens": 3, "totalTokens": 10},
        "metrics": {"latencyMs": 120},
    }))
}

async fn only_request(server: &MockServer) -> Request {
    let mut requests = server.received_requests().await.expect("mock records");
    assert_eq!(requests.len(), 1, "exactly one request");
    requests.remove(0)
}

fn body(request: &Request) -> Value {
    serde_json::from_slice(&request.body).expect("json body")
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {"answer": {"type": "string"}},
        "required": ["answer"],
    })
}

#[tokio::test]
async fn complete_sends_a_converse_request_with_the_api_key_as_bearer() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(converse_path(NOVA)))
        .and(header("authorization", "Bearer bedrock-test-key"))
        .and(header("x-gateway", "on"))
        .respond_with(reply(json!([{"text": "OK"}]), "end_turn"))
        .expect(1)
        .mount(&server)
        .await;

    let provider = provider(&server, NOVA);
    let mut request = ChatRequest::user_prompt("Reply with OK").with_max_tokens(16);
    request.system = Some("Be terse.".into());
    let response = provider.complete(request).await.expect("completes");

    assert_eq!(provider.name(), "bedrock");
    assert_eq!(response.text, "OK");
    assert_eq!(response.model, NOVA);
    let usage = response.usage.expect("usage");
    assert_eq!((usage.input_tokens, usage.output_tokens), (7, 3));
    assert_eq!(
        body(&only_request(&server).await),
        json!({
            "messages": [{"role": "user", "content": [{"text": "Reply with OK"}]}],
            "system": [{"text": "Be terse."}],
            "inferenceConfig": {"maxTokens": 16},
        })
    );
}

/// Nova and Claude accept a forced `toolChoice`; the tool's input is the
/// structured answer, and a reasoning block before it is skipped.
#[tokio::test]
async fn structured_output_reads_the_forced_tool_input() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(converse_path(NOVA)))
        .respond_with(reply(
            json!([
                {"reasoningContent": {"reasoningText": {"text": "thinking", "signature": "s"}}},
                {"toolUse": {"toolUseId": "tooluse_1", "name": "result", "input": {"answer": "4"}}},
            ]),
            "tool_use",
        ))
        .mount(&server)
        .await;

    let value = provider(&server, NOVA)
        .complete_structured_raw(ChatRequest::user_prompt("2+2?"), schema())
        .await
        .expect("structured");

    assert_eq!(value, json!({"answer": "4"}));
    let sent = body(&only_request(&server).await);
    assert_eq!(
        sent["toolConfig"],
        json!({
            "tools": [{"toolSpec": {
                "name": "result",
                "description": "Emit the structured result.",
                "inputSchema": {"json": schema()},
            }}],
            "toolChoice": {"tool": {"name": "result"}},
        })
    );
}

/// Converse answers `toolChoice.tool` from any other model with a
/// ValidationException, so it is left on `auto`; such a model may answer
/// with the JSON as text.
#[tokio::test]
async fn structured_output_without_a_forced_tool_accepts_json_text() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(converse_path(LLAMA)))
        .respond_with(reply(
            json!([{"text": "Here it is:\n```json\n{\"answer\": \"4\"}\n```"}]),
            "end_turn",
        ))
        .mount(&server)
        .await;

    let value = provider(&server, LLAMA)
        .complete_structured_raw(ChatRequest::user_prompt("2+2?"), schema())
        .await
        .expect("structured");

    assert_eq!(value, json!({"answer": "4"}));
    let sent = body(&only_request(&server).await);
    assert!(sent["toolConfig"].get("toolChoice").is_none(), "{sent}");
    assert_eq!(sent["toolConfig"]["tools"][0]["toolSpec"]["name"], "result");
}

#[tokio::test]
async fn a_structured_answer_cut_at_max_tokens_is_truncated_not_accepted() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(reply(
            json!([{"toolUse": {"toolUseId": "tooluse_1", "name": "result", "input": {}}}]),
            "max_tokens",
        ))
        .mount(&server)
        .await;

    let error = provider(&server, NOVA)
        .complete_structured_raw(ChatRequest::user_prompt("2+2?"), schema())
        .await
        .expect_err("truncated");

    assert!(
        matches!(
            error,
            LlmError::TruncatedResponse {
                completion_tokens: Some(3),
                ..
            }
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_answer_with_neither_a_tool_call_nor_json_is_an_unexpected_shape() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(reply(json!([{"text": "I cannot help."}]), "end_turn"))
        .mount(&server)
        .await;

    let error = provider(&server, LLAMA)
        .complete_structured_raw(ChatRequest::user_prompt("2+2?"), schema())
        .await
        .expect_err("no structured answer");

    assert!(matches!(error, LlmError::UnexpectedShape(_)), "{error:?}");
}

/// A throttled or refused call keeps its HTTP status, which is what the
/// fallback chain and the retry policy classify; the key never shows up in
/// the error.
#[tokio::test]
async fn throttling_and_access_errors_keep_their_status() {
    for (status, error_type) in [(429, "ThrottlingException"), (403, "AccessDeniedException")] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(status)
                    .insert_header("x-amzn-errortype", error_type)
                    .set_body_json(json!({"message": format!("{error_type} from mock")})),
            )
            .mount(&server)
            .await;

        let error = provider(&server, NOVA)
            .complete(ChatRequest::user_prompt("hi"))
            .await
            .expect_err("provider error");

        match &error {
            LlmError::Provider {
                status: got, body, ..
            } => {
                assert_eq!(*got, status);
                assert!(body.contains(error_type), "{body}");
            }
            other => panic!("expected a provider error, got {other:?}"),
        }
        assert!(!format!("{error:?}").contains("bedrock-test-key"));
    }
}
