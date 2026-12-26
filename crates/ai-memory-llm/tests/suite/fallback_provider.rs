//! Integration coverage for `FallbackLlmProvider` against real network
//! failures: a genuine connection-refused and a genuine client-side
//! timeout, each produced by a real `reqwest::Error` rather than a
//! hand-built `LlmError`. `fallback.rs`'s own unit tests cover the pure
//! chain-order/circuit/redaction logic with fake providers; this file
//! proves `LlmError::is_transient()` sees those two real failure classes
//! the same way when they arrive through an actual `OpenAiCompatProvider`
//! HTTP call, matching `docs/llm-provider-fallback.md`'s delivery-sequence
//! scenario (a candidate that first fails transiently, then a working one).

use std::time::Duration;

use ai_memory_llm::types::{ChatRequest, LlmOperationId};
use ai_memory_llm::{Candidate, FallbackLlmProvider, LlmProvider, OpenAiCompatProvider};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn compat_provider(
    base_url: impl Into<String>,
    model: &str,
    timeout_secs: u64,
) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(base_url.into(), None, model)
        .expect("provider builds")
        .with_timeout_secs(timeout_secs)
}

fn ok_response_body(content: &str) -> serde_json::Value {
    serde_json::json!({
        "id": "id",
        "object": "chat.completion",
        "created": 0,
        "model": "second-model",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop",
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 },
    })
}

/// Port 0 can never be listened on, so connecting to it fails inside
/// `connect()` on every platform, producing a real `reqwest::Error` with
/// `.is_connect() == true`. A bound-then-released ephemeral port is racy:
/// another test's mock server can claim it in between and answer.
async fn closed_port_url() -> String {
    "http://127.0.0.1:0/v1".to_owned()
}

#[tokio::test]
async fn a_real_connection_error_advances_to_the_next_candidate() {
    let unreachable_base = closed_port_url().await;
    let working = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_response_body("second answer")))
        .mount(&working)
        .await;

    let first = compat_provider(unreachable_base, "first-model", 5);
    let second = compat_provider(working.uri(), "second-model", 5);
    let chain = FallbackLlmProvider::new(vec![
        Candidate::new("openai-compat", "first-model", std::sync::Arc::new(first)),
        Candidate::new("openai-compat", "second-model", std::sync::Arc::new(second)),
    ]);

    let response = chain
        .complete(ChatRequest::user_prompt("hi"))
        .await
        .expect("a real connection error must advance to the next candidate");
    assert_eq!(response.text, "second answer");
}

#[rstest::rstest]
#[case::all_unreachable(false, "fallback-transport-unreachable")]
#[case::mixed_with_http_503(true, "all-candidates-failed")]
#[tokio::test]
async fn aggregate_retains_transport_outage_through_open_circuits(
    #[case] respond_with_503: bool,
    #[case] expected_class: &str,
) {
    let unreachable = closed_port_url().await;
    let other = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&other)
        .await;
    let other_url = if respond_with_503 {
        format!("{}/v1", other.uri())
    } else {
        unreachable.clone()
    };
    let chain = FallbackLlmProvider::new(vec![
        Candidate::new(
            "openai-compat",
            "first-model",
            std::sync::Arc::new(compat_provider(unreachable, "first-model", 5)),
        ),
        Candidate::new(
            "openai-compat",
            "second-model",
            std::sync::Arc::new(compat_provider(other_url, "second-model", 5)),
        ),
    ]);

    for attempted in [2, 0] {
        let error = chain
            .complete_structured_raw_with_operation_id(
                ChatRequest::user_prompt("hi"),
                serde_json::json!({"type": "object", "properties": {}}),
                LlmOperationId::new(),
            )
            .await
            .expect_err("the chain cannot answer");
        assert_eq!(error.class(), expected_class);
        assert!(
            error
                .to_string()
                .contains(&format!("after {attempted} candidate(s)"))
        );
        assert!(
            !error.is_transient(),
            "immediate retries must stay disabled"
        );
    }
}

#[tokio::test]
async fn a_real_client_timeout_advances_to_the_next_candidate() {
    let slow = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(ok_response_body("too slow"))
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&slow)
        .await;
    let working = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_response_body("second answer")))
        .mount(&working)
        .await;

    // `with_timeout_secs` only accepts whole seconds, so the mock's
    // artificial delay is set well beyond the 1s client timeout — a real
    // `reqwest::Error::is_timeout() == true`, not a race.
    let first = compat_provider(slow.uri(), "first-model", 1);
    let second = compat_provider(working.uri(), "second-model", 5);
    let chain = FallbackLlmProvider::new(vec![
        Candidate::new("openai-compat", "first-model", std::sync::Arc::new(first)),
        Candidate::new("openai-compat", "second-model", std::sync::Arc::new(second)),
    ]);

    let response = chain
        .complete(ChatRequest::user_prompt("hi"))
        .await
        .expect("a real client timeout must advance to the next candidate");
    assert_eq!(response.text, "second answer");
}

// ---------------------------------------------------------------------------
// Credit / quota exhaustion through real providers built by `build_provider`,
// each answering with its provider's documented out-of-credit body.
// ---------------------------------------------------------------------------

mod quota {
    use ai_memory_llm::types::ChatRequest;
    use ai_memory_llm::{
        Candidate, DEFAULT_QUOTA_COOLDOWN, ExtraHeaders, FallbackLlmProvider, LlmError,
        LlmProvider, ProviderAuth, ProviderChoice, ProviderConfig, build_provider,
    };
    use secrecy::SecretString;
    use wiremock::matchers::{any, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::ok_response_body;

    const ANTHROPIC_CREDIT: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits."},"request_id":"req_test"}"#;
    const ANTHROPIC_BAD_KEY: &str =
        r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
    const OPENAI_INSUFFICIENT_QUOTA: &str = r#"{"error":{"message":"You exceeded your current quota, please check your plan and billing details.","type":"insufficient_quota","param":null,"code":"insufficient_quota"}}"#;
    const OPENROUTER_CREDITS: &str = r#"{"error":{"message":"Insufficient credits. Add more using https://openrouter.ai/settings/credits","code":402}}"#;
    const ANTHROPIC_SECRET: &str = "sk-ant-api03-quota-test-secret-0123456789";
    const OPENAI_SECRET: &str = "sk-proj-quota-test-secret-0123456789";

    async fn answering(status: u16, body: &'static str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(status).set_body_raw(body.as_bytes(), "application/json"),
            )
            .mount(&server)
            .await;
        server
    }

    async fn answering_ok(text: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_json(ok_response_body(text)))
            .mount(&server)
            .await;
        server
    }

    fn anthropic_ok(text: &str) -> serde_json::Value {
        serde_json::json!({
            "model": "claude-sonnet",
            "content": [{ "type": "text", "text": text }],
            "usage": { "input_tokens": 1, "output_tokens": 1 }
        })
    }

    fn candidate(
        choice: ProviderChoice,
        model: &str,
        auth: ProviderAuth,
        base: String,
    ) -> Candidate {
        let provider = build_provider(ProviderConfig {
            provider: choice,
            model: model.into(),
            auth,
            base_url: Some(base),
            compat_strict: false,
            compat_disable_thinking: false,
            compat_stream: None,
            request_timeout_secs: 5,
            reasoning_effort: None,
            temperature: None,
            extra_headers: ExtraHeaders::default(),
            request_metadata_headers: false,
        })
        .expect("provider builds");
        Candidate::new(choice.name(), model, provider)
    }

    fn anthropic(base: String) -> Candidate {
        candidate(
            ProviderChoice::Anthropic,
            "claude-sonnet",
            ProviderAuth::required_api_key_from_env(
                "ANTHROPIC_API_KEY",
                Some(SecretString::from(ANTHROPIC_SECRET.to_string())),
            ),
            base,
        )
    }

    fn openai(base: String) -> Candidate {
        candidate(
            ProviderChoice::OpenAi,
            "gpt-mini",
            ProviderAuth::required_api_key_from_env(
                "OPENAI_API_KEY",
                Some(SecretString::from(OPENAI_SECRET.to_string())),
            ),
            base,
        )
    }

    fn compat(base: String, model: &str) -> Candidate {
        candidate(
            ProviderChoice::OpenAiCompat,
            model,
            ProviderAuth::optional_api_key_from_env("LLM_API_KEY", None),
            base,
        )
    }

    async fn hits(server: &MockServer) -> usize {
        server
            .received_requests()
            .await
            .expect("mock records")
            .len()
    }

    /// The reported scenario: Anthropic primary out of credit (HTTP 400),
    /// OpenAI fallback healthy. The fallback answers, the primary is not
    /// called again inside the quota window, it is probed once the window
    /// ends, and it takes back over once it answers.
    #[tokio::test]
    async fn anthropic_out_of_credit_fails_over_to_openai_then_recovers() {
        let primary = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_raw(ANTHROPIC_CREDIT.as_bytes(), "application/json"),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&primary)
            .await;
        let recovery = Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(anthropic_ok("from anthropic")))
            .mount_as_scoped(&primary)
            .await;
        let fallback = answering_ok("from openai").await;
        let chain =
            FallbackLlmProvider::new(vec![anthropic(primary.uri()), openai(fallback.uri())]);

        for _ in 0..2 {
            let response = chain
                .complete(ChatRequest::user_prompt("hi"))
                .await
                .unwrap();
            assert_eq!(response.text, "from openai");
        }
        assert!(
            recovery.received_requests().await.is_empty(),
            "the exhausted primary is not hammered"
        );
        assert_eq!(hits(&fallback).await, 2);
        let health = chain.candidate_health();
        assert_eq!(health[0].last_error_status, Some(400));
        assert_eq!(health[0].circuit_reason.as_deref(), Some("quota-exhausted"));
        assert!(health[1].last_selected);

        // Only pause between calls. Auto-advancing a paused clock during real
        // socket I/O could fire the HTTP client's timeout before the reply.
        tokio::time::pause();
        tokio::time::advance(DEFAULT_QUOTA_COOLDOWN).await;
        tokio::time::resume();
        assert!(chain.candidate_health()[0].circuit_open_until.is_none());
        let response = chain
            .complete(ChatRequest::user_prompt("hi"))
            .await
            .unwrap();
        assert_eq!(
            response.text, "from anthropic",
            "the topped-up primary takes back over"
        );
        assert_eq!(recovery.received_requests().await.len(), 1);
        assert_eq!(hits(&fallback).await, 2);
        assert!(chain.candidate_health()[0].last_selected);
    }

    /// OpenAI's `429 insufficient_quota` and OpenRouter's `402` both advance,
    /// each provider is called exactly once (no in-place retry), and the
    /// third candidate answers.
    #[tokio::test]
    async fn openai_insufficient_quota_and_openrouter_402_advance_once_each() {
        let openai_server = answering(429, OPENAI_INSUFFICIENT_QUOTA).await;
        let router = answering(402, OPENROUTER_CREDITS).await;
        let working = answering_ok("third").await;
        let chain = FallbackLlmProvider::new(vec![
            openai(openai_server.uri()),
            compat(format!("{}/v1", router.uri()), "router-model"),
            compat(format!("{}/v1", working.uri()), "working-model"),
        ]);

        let response = chain
            .complete(ChatRequest::user_prompt("hi"))
            .await
            .unwrap();
        assert_eq!(response.text, "third");
        assert_eq!(hits(&openai_server).await, 1);
        assert_eq!(hits(&router).await, 1);
        assert_eq!(hits(&working).await, 1);
        let health = chain.candidate_health();
        assert_eq!(
            health[0].last_error_class.as_deref(),
            Some("quota-exhausted")
        );
        assert_eq!(
            health[1].last_error_class.as_deref(),
            Some("quota-exhausted")
        );
        assert_eq!(health[1].last_error_status, Some(402));
    }

    /// A genuinely invalid key is the operator's to fix: no failover.
    #[tokio::test]
    async fn an_invalid_anthropic_key_does_not_fail_over() {
        let primary = answering(401, ANTHROPIC_BAD_KEY).await;
        let fallback = answering_ok("unreachable").await;
        let chain =
            FallbackLlmProvider::new(vec![anthropic(primary.uri()), openai(fallback.uri())]);
        let err = chain
            .complete(ChatRequest::user_prompt("hi"))
            .await
            .expect_err("an invalid key stops the chain");
        assert_eq!(err.http_status(), Some(401));
        assert!(!err.should_fail_over());
        assert_eq!(hits(&fallback).await, 0);
    }

    /// Every candidate out of credit: one bounded, redacted aggregate that
    /// names each candidate's class and status, never a body or a key.
    #[tokio::test]
    async fn every_provider_out_of_credit_returns_a_redacted_aggregate() {
        let primary = answering(400, ANTHROPIC_CREDIT).await;
        let fallback = answering(429, OPENAI_INSUFFICIENT_QUOTA).await;
        let router = answering(402, OPENROUTER_CREDITS).await;
        let chain = FallbackLlmProvider::new(vec![
            anthropic(primary.uri()),
            openai(fallback.uri()),
            compat(format!("{}/v1", router.uri()), "router-model"),
        ]);
        let err = chain
            .complete(ChatRequest::user_prompt("hi"))
            .await
            .expect_err("nothing answers");
        let rendered = err.to_string();
        assert!(
            matches!(err, LlmError::FallbackQuotaExhausted { attempted: 3, .. }),
            "{rendered}"
        );
        assert!(
            rendered.contains("anthropic/claude-sonnet: quota-exhausted 400"),
            "{rendered}"
        );
        assert!(
            rendered.contains("openai/gpt-mini: quota-exhausted 429"),
            "{rendered}"
        );
        assert!(
            rendered.contains("openai-compat/router-model: quota-exhausted 402"),
            "{rendered}"
        );
        for leak in [
            ANTHROPIC_SECRET,
            OPENAI_SECRET,
            "credit balance",
            "Insufficient credits",
        ] {
            assert!(!rendered.contains(leak), "{leak} leaked: {rendered}");
        }
        assert!(!format!("{:?}", chain.candidate_health()).contains("credit balance"));
    }
}

// ---------------------------------------------------------------------------
// A provider that is out of service: a gateway with no backend, or a refused
// connection.
// ---------------------------------------------------------------------------

mod outage {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use ai_memory_llm::types::ChatRequest;
    use ai_memory_llm::{Candidate, FallbackLlmProvider, LlmError, LlmProvider};
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{closed_port_url, compat_provider, ok_response_body};

    const NO_BACKEND: &str =
        r#"{"error":{"type":"llm_unavailable","message":"SENTINEL_PRIVATE_BODY"}}"#;
    const QUOTA: &str = r#"{"error":{"code":"insufficient_quota"}}"#;

    async fn answering(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }

    fn failing(status: u16, body: &str) -> ResponseTemplate {
        ResponseTemplate::new(status)
            .insert_header("retry-after", "120")
            .set_body_raw(body.as_bytes(), "application/json")
    }

    fn chain(urls: &[String]) -> FallbackLlmProvider {
        FallbackLlmProvider::new(
            urls.iter()
                .map(|url| {
                    let provider = Arc::new(compat_provider(url, "model", 1));
                    Candidate::new("openai-compat", "model", provider)
                })
                .collect(),
        )
    }

    async fn ask(chain: &FallbackLlmProvider) -> Result<String, LlmError> {
        chain
            .complete(ChatRequest::user_prompt("hi"))
            .await
            .map(|response| response.text)
    }

    /// The retry hint keeps the primary out of the chain; it never delays the
    /// fallback.
    #[tokio::test]
    async fn a_gateway_without_a_backend_hands_the_request_over_at_once() {
        let primary = answering(failing(503, NO_BACKEND)).await;
        let working =
            answering(ResponseTemplate::new(200).set_body_json(ok_response_body("fallback"))).await;
        let chain = chain(&[primary.uri(), working.uri()]);
        let started = Instant::now();
        for _ in 0..2 {
            assert_eq!(ask(&chain).await.unwrap(), "fallback");
        }
        assert!(started.elapsed() < Duration::from_secs(20));
        let primary = primary.received_requests().await.unwrap();
        let working = working.received_requests().await.unwrap();
        assert_eq!(primary.len(), 1, "the open circuit skips the primary");
        assert_eq!(working.len(), 2);
        assert_eq!(primary[0].method, working[0].method);
    }

    /// Control: a rejected request is not an outage and stays with the primary.
    #[tokio::test]
    async fn a_rejected_request_never_reaches_the_fallback() {
        let primary = answering(failing(400, NO_BACKEND)).await;
        let working =
            answering(ResponseTemplate::new(200).set_body_json(ok_response_body("fallback"))).await;
        let error = ask(&chain(&[primary.uri(), working.uri()]))
            .await
            .unwrap_err();
        assert_eq!(error.http_status(), Some(400));
        assert_eq!(error.provider_outage(), None);
        assert!(working.received_requests().await.unwrap().is_empty());
    }

    /// Each row is a fallback behind a primary with no backend, and whether
    /// that fallback's model may have received the request.
    #[tokio::test]
    async fn a_chain_with_every_candidate_out_reports_the_outage() {
        let primary = answering(failing(503, NO_BACKEND)).await;
        let slow = answering(
            ResponseTemplate::new(200)
                .set_body_json(ok_response_body("late"))
                .set_delay(Duration::from_secs(3)),
        )
        .await;
        let quota = answering(failing(429, QUOTA)).await;
        let limited = answering(failing(429, r#"{"error":{"type":"rate_limit_error"}}"#)).await;
        let overloaded = answering(failing(503, "")).await;
        for (fallback, refused) in [
            (primary.uri(), true),
            (closed_port_url().await, true),
            (quota.uri(), true),
            (limited.uri(), true),
            (slow.uri(), false),
            (overloaded.uri(), false),
        ] {
            let chain = chain(&[primary.uri(), fallback]);
            let error = ask(&chain).await.unwrap_err();
            let outage = error.provider_outage().expect("the chain is out");
            assert_eq!((outage.attempted, outage.refused), (2, refused), "{error}");
            assert!(outage.retry_after.unwrap() <= Duration::from_secs(120));
            assert!(outage.retry_after.unwrap() > Duration::from_secs(20));
            assert!(!error.is_transient(), "no in-place retry of a whole chain");
            assert!(!format!("{error:?}").contains("SENTINEL"), "{error:?}");

            // With both circuits open the outage is known without a request.
            let skipped = ask(&chain).await.unwrap_err().provider_outage().unwrap();
            assert_eq!((skipped.attempted, skipped.refused), (0, true));
        }
    }

    /// Control: overloads without the error type are not an outage.
    #[tokio::test]
    async fn untyped_overloads_are_not_an_outage() {
        let overloaded = answering(failing(503, "")).await;
        let error = ask(&chain(&[overloaded.uri(), overloaded.uri()]))
            .await
            .unwrap_err();
        assert_eq!(error.class(), "all-candidates-failed");
        assert_eq!(error.provider_outage(), None);
    }
}
