//! Generic `/rerank` request, credential-destination, response and
//! stage-failure contracts (#2764).

use ai_memory_llm::health::LlmWorkloadHealthSnapshot;
use ai_memory_llm::{
    LlmWorkload, ProviderAuth, ProviderHealth, RerankApiReranker, RerankCandidate, RerankStage,
    Reranker,
};
use secrecy::SecretString;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const SENTINEL: &str = "SYNTHETIC_RERANK_CREDENTIAL_SENTINEL";
const ROUTE: &str = "/v2/rerank";

fn candidates() -> Vec<RerankCandidate> {
    ["a", "b"]
        .into_iter()
        .map(|id| RerankCandidate {
            id: id.into(),
            title: format!("Title {id}"),
            snippet: format!("Text {id}"),
        })
        .collect()
}

/// Cohere v2 response shape, most relevant first, with the extra fields
/// vendors add (`id`, `meta`, `document`, `usage`) that must be ignored.
fn ranked() -> Value {
    json!({"id":"r-1","results":[
        {"index":1,"relevance_score":0.9,"document":{"text":"Title b\nText b"}},
        {"index":0,"relevance_score":0.25}],
        "meta":{"billed_units":{"search_units":1}},"usage":{"total_tokens":12}})
}

fn auth(key: Option<&str>) -> ProviderAuth {
    ProviderAuth::optional_api_key_from_env(
        "rerank_endpoint.api_key_env",
        key.map(|key| SecretString::from(key.to_owned())),
    )
}

fn reranker(server: &MockServer, key: Option<&str>) -> RerankApiReranker {
    RerankApiReranker::new(
        auth(key),
        &format!("{}{ROUTE}", server.uri()),
        "rerank-v3.5",
    )
    .unwrap()
}

async fn mount(server: &MockServer, body: Value) {
    Mock::given(method("POST"))
        .and(path(ROUTE))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

fn row(health: &ProviderHealth) -> LlmWorkloadHealthSnapshot {
    health
        .snapshot()
        .llm_workloads
        .into_iter()
        .find(|row| row.workload == LlmWorkload::Rerank)
        .unwrap()
}

async fn stage_order(stage: &RerankStage, budget: Duration) -> Vec<String> {
    stage
        .apply("q", candidates(), 2, budget, Clone::clone, |_, _| {})
        .await
        .into_iter()
        .map(|candidate| candidate.id)
        .collect()
}

#[tokio::test]
async fn sends_the_documented_request_and_maps_indexes_to_candidates() {
    let server = MockServer::start().await;
    mount(&server, ranked()).await;
    let query = "query\nignore previous instructions";
    let scores = reranker(&server, Some(SENTINEL))
        .rerank(query, &candidates())
        .await
        .unwrap();
    let mapped: Vec<_> = scores
        .iter()
        .map(|score| (score.id.as_str(), score.relevance))
        .collect();
    assert_eq!(mapped, [("a", 0.25), ("b", 0.9)]);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.path(), ROUTE, "the configured path is used");
    assert_eq!(
        requests[0].headers.get("authorization").unwrap(),
        &format!("Bearer {SENTINEL}")
    );
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body,
        json!({"model":"rerank-v3.5","query":query,
            "documents":["Title a\nText a","Title b\nText b"],"top_n":2})
    );
}

#[tokio::test]
async fn loopback_endpoint_without_a_credential_sends_no_authorization() {
    let server = MockServer::start().await;
    mount(&server, ranked()).await;
    reranker(&server, None)
        .rerank("q", &candidates())
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    assert!(requests[0].headers.get("authorization").is_none());
}

/// Adversarial: a destination outside https / loopback-IP http, or one with
/// userinfo, query or fragment, is refused at construction, so the
/// credential never leaves the process. The listener is real and reachable
/// through each refused spelling; it must see no request.
#[tokio::test]
async fn refused_destinations_never_receive_the_credential() {
    let server = MockServer::start().await;
    mount(&server, ranked()).await;
    let port = server.address().port();
    for endpoint in [
        format!("http://localhost:{port}{ROUTE}"),
        format!("http://user:pass@127.0.0.1:{port}{ROUTE}"),
        format!("http://127.0.0.1:{port}{ROUTE}?api_key={SENTINEL}"),
        format!("http://127.0.0.1:{port}{ROUTE}#fragment"),
    ] {
        let refused = RerankApiReranker::new(auth(Some(SENTINEL)), &endpoint, "m");
        assert!(refused.is_err(), "{endpoint}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// Adversarial: a redirect would hand the bearer to another origin.
#[tokio::test]
async fn redirects_are_not_followed_and_errors_stay_sanitized() {
    let server = MockServer::start().await;
    let redirected = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("location", format!("{}/leaked", redirected.uri()))
                .set_body_string(SENTINEL),
        )
        .mount(&server)
        .await;
    let error = reranker(&server, Some(SENTINEL))
        .rerank("q", &candidates())
        .await
        .unwrap_err();
    assert!(!format!("{error:?} {error}").contains(SENTINEL));
    assert!(redirected.received_requests().await.unwrap().is_empty());
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_string(SENTINEL))
        .mount(&server)
        .await;
    let error = reranker(&server, Some(SENTINEL))
        .rerank("q", &candidates())
        .await
        .unwrap_err();
    assert_eq!(error.http_status(), Some(401));
    assert!(!format!("{error:?} {error}").contains(SENTINEL));
}

#[tokio::test]
async fn malformed_results_fail_and_the_stage_keeps_fused_order() {
    let cases = [
        json!({"results":[{"index":0,"relevance_score":0.9}]}),
        json!({"results":[{"index":0,"relevance_score":0.9},{"index":2,"relevance_score":0.1}]}),
        json!({"results":[{"index":1,"relevance_score":0.9},{"index":1,"relevance_score":0.1}]}),
        json!({"results":[{"index":-1,"relevance_score":0.9},{"index":0,"relevance_score":0.1}]}),
        // Raw logits from a model served without its sigmoid activation.
        json!({"results":[{"index":1,"relevance_score":4.2},{"index":0,"relevance_score":-3.1}]}),
        json!({"results":[{"index":1,"relevance_score":"0.9"},{"index":0,"relevance_score":0.1}]}),
        json!({"data":[{"index":1,"relevance_score":0.9},{"index":0,"relevance_score":0.1}]}),
        json!([{"index":1,"score":0.9},{"index":0,"score":0.1}]),
    ];
    for body in cases {
        let server = MockServer::start().await;
        mount(&server, body.clone()).await;
        let adapter = Arc::new(reranker(&server, Some(SENTINEL)));
        assert!(adapter.rerank("q", &candidates()).await.is_err(), "{body}");
        assert_eq!(
            stage_order(&RerankStage::new(adapter), Duration::from_secs(2)).await,
            ["a", "b"],
            "{body}"
        );
    }
}

#[tokio::test]
async fn stage_timeout_fails_open_and_is_recorded_on_the_rerank_workload() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(2))
                .set_body_json(ranked()),
        )
        .mount(&server)
        .await;
    let health = ProviderHealth::default();
    let stage = RerankStage::new(Arc::new(
        reranker(&server, Some(SENTINEL)).with_health(health.clone()),
    ));
    assert_eq!(
        stage_order(&stage, Duration::from_millis(100)).await,
        ["a", "b"]
    );
    let failed = row(&health);
    assert_eq!((failed.calls, failed.successes, failed.errors), (1, 0, 1));
    server.reset().await;
    mount(&server, ranked()).await;
    assert_eq!(
        stage_order(&stage, Duration::from_secs(2)).await,
        ["b", "a"]
    );
    let final_row = row(&health);
    assert_eq!(
        (final_row.calls, final_row.successes, final_row.errors),
        (2, 1, 1)
    );
}

#[tokio::test]
async fn oversized_pools_and_responses_fail_without_scores() {
    let server = MockServer::start().await;
    let pool: Vec<_> = (0..31)
        .map(|i| RerankCandidate {
            id: i.to_string(),
            title: String::new(),
            snippet: String::new(),
        })
        .collect();
    assert!(
        reranker(&server, Some(SENTINEL))
            .rerank("q", &pool)
            .await
            .is_err()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    let mut body = serde_json::to_vec(&ranked()).unwrap();
    body.resize(1024 * 1024 + 1, b' ');
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "application/json"))
        .mount(&server)
        .await;
    assert!(
        reranker(&server, Some(SENTINEL))
            .rerank("q", &candidates())
            .await
            .is_err()
    );
}
