//! Gemini's output-budget stop must reach callers that recover by splitting
//! structured batches; plain completions can still use partial prose.

use std::sync::Arc;

use ai_memory_llm::fallback::{Candidate, FallbackLlmProvider};
use ai_memory_llm::health::{ProviderHealth, ProviderHealthStatus};
use ai_memory_llm::{
    ChatRequest, ExtraHeaders, GeminiProvider, LlmError, LlmOperationId, LlmProvider, LlmWorkload,
    ProviderAuth, ProviderChoice, ProviderConfig, ReasoningEffort, build_provider,
};
use secrecy::SecretString;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MODEL: &str = "gemini-2.5-flash";

fn reply(text: Option<&str>, finish_reason: Option<&str>) -> Value {
    let mut candidate = json!({});
    if let Some(text) = text {
        candidate["content"] = json!({"role": "model", "parts": [{"text": text}]});
    }
    if let Some(finish_reason) = finish_reason {
        candidate["finishReason"] = json!(finish_reason);
    }
    json!({
        "candidates": [candidate],
        "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 2000},
        "modelVersion": MODEL,
    })
}

async fn provider(response: Value, requests: u64) -> (MockServer, GeminiProvider) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1beta/models/{MODEL}:generateContent")))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(requests)
        .mount(&server)
        .await;
    let provider = GeminiProvider::new(SecretString::from("synthetic-test-key"), MODEL)
        .unwrap()
        .with_base_url(server.uri());
    (server, provider)
}

fn schema() -> Value {
    json!({"type": "object", "properties": {"items": {"type": "array", "items": {"type": "string"}}}})
}

fn request(prompt: &str) -> ChatRequest {
    ChatRequest {
        max_tokens: 2000,
        ..ChatRequest::user_prompt(prompt)
    }
}

#[rstest::rstest]
#[case::measured(Some(json!({"promptTokenCount": 73, "candidatesTokenCount": 19})), (1, 73, 19))]
#[case::zero(Some(json!({"promptTokenCount": 0, "candidatesTokenCount": 0})), (1, 0, 0))]
#[case::unreported(None, (0, 0, 0))]
#[case::no_token_fields(Some(json!({"totalTokenCount": 92})), (0, 0, 0))]
#[case::input_only(Some(json!({"promptTokenCount": 73})), (1, 73, 0))]
#[tokio::test]
async fn structured_summary_health_preserves_wire_usage(
    #[case] metadata: Option<Value>,
    #[case] expected: (u64, u64, u64),
) {
    let mut response = reply(Some(r#"{"items":["ok"]}"#), Some("STOP"));
    match metadata {
        Some(usage) => response["usageMetadata"] = usage,
        None => {
            response.as_object_mut().unwrap().remove("usageMetadata");
        }
    }
    let (_server, provider) = provider(response, 2).await;
    let chain = FallbackLlmProvider::new(vec![Candidate::new("gemini", MODEL, Arc::new(provider))]);
    let health = ProviderHealth::default();
    let llm = health.wrap_llm_provider(Arc::new(chain), "gemini", MODEL, None);
    for workload in [LlmWorkload::Consolidation, LlmWorkload::Unspecified] {
        let prompt = request("Summarize");
        let result: Value = if workload == LlmWorkload::Unspecified {
            ai_memory_llm::complete_structured(llm.as_ref(), prompt)
                .await
                .unwrap()
        } else {
            ai_memory_llm::complete_structured_with_operation_id(
                llm.as_ref(),
                prompt,
                LlmOperationId::for_workload(workload),
            )
            .await
            .unwrap()
        };
        assert_eq!(result, json!({"items":["ok"]}));
        let snapshot = health.snapshot();
        let row = snapshot
            .llm_workloads
            .iter()
            .find(|row| row.workload == workload)
            .unwrap();
        assert_eq!((row.calls, row.successes, row.errors), (1, 1, 0));
        assert_ne!(row.estimated_input_tokens, expected.1);
        assert_ne!(row.estimated_output_tokens, expected.2);
        assert_eq!(
            (
                row.usage_reported_calls,
                row.reported_input_tokens,
                row.reported_output_tokens
            ),
            expected
        );
    }
}

#[rstest::rstest]
#[case::incomplete_json(Some(r#"{"items":["partial"#))]
#[case::valid_json(Some(r#"{"items":[]}"#))]
#[case::empty_text(Some(""))]
#[case::absent_content(None)]
#[tokio::test]
async fn gemini_structured_max_tokens_is_truncated_before_parsing(#[case] text: Option<&str>) {
    let (_server, provider) = provider(reply(text, Some("MAX_TOKENS")), 2).await;
    for operation_id in [
        None,
        Some(LlmOperationId::for_workload(LlmWorkload::Profile)),
    ] {
        let request = request("Classify these sentences");
        let result = match operation_id {
            Some(operation_id) => {
                provider
                    .complete_structured_raw_with_operation_id(request, schema(), operation_id)
                    .await
            }
            None => provider.complete_structured_raw(request, schema()).await,
        };
        let error = result.expect_err("a budget stop must not become a structured result");
        match &error {
            LlmError::TruncatedResponse {
                model,
                completion_tokens,
            } => {
                assert_eq!(model, MODEL);
                assert_eq!(*completion_tokens, Some(2000));
            }
            other => panic!("expected TruncatedResponse, got {other:?}"),
        }
        assert_eq!(error.class(), "truncated-response");
        assert!(!error.is_transient());
        assert!(!error.to_string().contains("partial"));
    }
}

#[tokio::test]
async fn gemini_budget_stop_without_usage_has_no_completion_token_count() {
    let mut response = reply(None, Some("MAX_TOKENS"));
    response.as_object_mut().unwrap().remove("usageMetadata");
    let (_server, provider) = provider(response, 1).await;
    let error = provider
        .complete_structured_raw(request("Classify"), schema())
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        LlmError::TruncatedResponse {
            completion_tokens: None,
            ..
        }
    ));
}

#[rstest::rstest]
#[case::normal_stop(Some("STOP"))]
#[case::legacy_missing_reason(None)]
#[tokio::test]
async fn gemini_complete_structured_json_still_succeeds(#[case] finish_reason: Option<&str>) {
    let (_server, provider) = provider(reply(Some(r#"{"items":["ok"]}"#), finish_reason), 1).await;
    let value = provider
        .complete_structured_raw(request("Classify"), schema())
        .await
        .unwrap();
    assert_eq!(value, json!({"items": ["ok"]}));
}

#[tokio::test]
async fn gemini_non_budget_parse_and_missing_content_errors_are_preserved() {
    let (_server, malformed) = provider(reply(Some("incomplete JSON"), Some("STOP")), 1).await;
    assert!(matches!(
        malformed
            .complete_structured_raw(request("Classify"), schema())
            .await,
        Err(LlmError::Serde(_))
    ));
    let (_server, blocked) = provider(reply(None, Some("SAFETY")), 1).await;
    assert!(matches!(
        blocked
            .complete_structured_raw(request("Classify"), schema())
            .await,
        Err(LlmError::UnexpectedShape(_))
    ));
}

#[tokio::test]
async fn gemini_plain_max_tokens_keeps_partial_text_and_usage() {
    let (_server, provider) = provider(reply(Some("partial prose"), Some("MAX_TOKENS")), 1).await;
    let response = provider.complete(request("Write prose")).await.unwrap();
    assert_eq!(response.text, "partial prose");
    let usage = response.usage.unwrap();
    assert_eq!(usage.input_tokens, 7);
    assert_eq!(usage.output_tokens, 2000);
}

#[tokio::test]
async fn gemini_budget_stop_keeps_profile_call_and_error_accounting() {
    let (_server, provider) = provider(reply(Some(r#"{"items":[]}"#), Some("MAX_TOKENS")), 1).await;
    let health = ProviderHealth::default();
    let wrapped = health.wrap_llm_provider(Arc::new(provider), "gemini", MODEL, None);
    let error = wrapped
        .complete_structured_raw_with_operation_id(
            request("Classify"),
            schema(),
            LlmOperationId::for_workload(LlmWorkload::Profile),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, LlmError::TruncatedResponse { .. }));
    let snapshot = health.snapshot();
    let profile = snapshot
        .llm_workloads
        .iter()
        .find(|row| row.workload == LlmWorkload::Profile)
        .unwrap();
    assert_eq!(
        (profile.calls, profile.successes, profile.errors),
        (1, 0, 1)
    );
    assert!(profile.estimated_input_tokens > 0);
    assert_eq!(
        profile.last_error_class.as_deref(),
        Some("truncated-response")
    );
    assert_eq!(snapshot.llm.status, ProviderHealthStatus::Error);
}

#[tokio::test]
async fn factory_built_gemini_sends_thinking_level_and_ignores_thought_parts() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1beta/models/gemini-4-hydrogen:generateContent"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "text": "chain of thought", "thought": true },
                        { "text": r#"{"items":["ok"]}"# }
                    ]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": { "promptTokenCount": 12, "candidatesTokenCount": 5 },
            "modelVersion": "gemini-4-hydrogen"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = build_provider(ProviderConfig {
        provider: ProviderChoice::Gemini,
        model: "gemini-4-hydrogen".into(),
        auth: ProviderAuth::required_api_key_from_env(
            "GEMINI_API_KEY",
            Some(SecretString::from("synthetic-test-key")),
        ),
        base_url: Some(server.uri()),
        compat_strict: false,
        compat_disable_thinking: false,
        compat_stream: None,
        request_timeout_secs: ai_memory_llm::DEFAULT_REQUEST_TIMEOUT_SECS,
        reasoning_effort: Some(ReasoningEffort::Low),
        temperature: None,
        extra_headers: ExtraHeaders::default(),
        request_metadata_headers: false,
    })
    .unwrap();

    let value = provider
        .complete_structured_raw(request("Classify"), schema())
        .await
        .unwrap();
    assert_eq!(value, json!({ "items": ["ok"] }));

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body.pointer("/generationConfig/thinkingConfig"),
        Some(&json!({ "thinkingLevel": "LOW" }))
    );
}
