//! Startup selection of the Decisions `choice` reranker through normal configuration.

use super::*;
use crate::config::{Config, RuntimeEnv};
use ai_memory_llm::{ProviderHealth, RerankCandidate};
use axum::http::HeaderMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Notify, Semaphore};

type Seen = Arc<Mutex<Vec<(Option<String>, serde_json::Value)>>>;

const SENTINEL: &str = "SYNTHETIC_CREDENTIAL_SENTINEL";
const SELECTOR_ERROR: &str =
    "AI_MEMORY_RERANKER=decisions-choice requires OPENAI_API_KEY and llm_model";

#[derive(Clone)]
enum Reply {
    Prefer(Vec<(&'static str, f64)>),
    Status(u16),
    Refusal,
    SlowPrefer(Duration, Vec<(&'static str, f64)>),
    HeldPrefer {
        arrived: Arc<Notify>,
        release: Arc<Semaphore>,
    },
}

fn preferred(order: &[(&'static str, f64)]) -> serde_json::Value {
    serde_json::json!({
        "model": "gpt-6-luna",
        "answers": [{
            "type": "choice",
            "name": "rerank",
            "choice": order[0].0,
            "confidence": order[0].1,
            "probabilities": order
                .iter()
                .map(|(value, probability)| serde_json::json!({
                    "value": value,
                    "probability": probability,
                }))
                .collect::<Vec<_>>(),
        }],
        "usage": {"input_tokens": 100, "output_tokens": 0, "total_tokens": 100},
    })
}

/// Loopback stand-in for `POST /v1/decisions`; records each request's
/// `authorization` header and JSON body before it answers.
async fn responder(mode: Reply) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let recorded = seen.clone();
    let app = axum::Router::new().route(
        "/v1/decisions",
        axum::routing::post(
            move |headers: HeaderMap, body: axum::Json<serde_json::Value>| {
                let recorded = recorded.clone();
                let mode = mode.clone();
                async move {
                    let authorization = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .map(|value| value.to_str().unwrap_or_default().to_owned());
                    recorded.lock().unwrap().push((authorization, body.0));
                    match mode {
                        Reply::Prefer(order) => {
                            (StatusCode::OK, axum::Json(preferred(&order))).into_response()
                        }
                        Reply::SlowPrefer(delay, order) => {
                            tokio::time::sleep(delay).await;
                            (StatusCode::OK, axum::Json(preferred(&order))).into_response()
                        }
                        Reply::HeldPrefer { arrived, release } => {
                            arrived.notify_one();
                            release.acquire().await.unwrap().forget();
                            (
                                StatusCode::OK,
                                axum::Json(preferred(&[("c", 0.7), ("b", 0.2), ("a", 0.1)])),
                            )
                                .into_response()
                        }
                        Reply::Status(status) => (
                            StatusCode::from_u16(status).unwrap(),
                            axum::Json(serde_json::json!({})),
                        )
                            .into_response(),
                        Reply::Refusal => (
                            StatusCode::OK,
                            axum::Json(serde_json::json!({
                                "model": "gpt-6-luna",
                                "answers": [{"type": "refusal", "name": "rerank"}],
                            })),
                        )
                            .into_response(),
                    }
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}"), seen)
}

struct Fixture {
    _tmp: TempDir,
    store: Store,
    wiki: Wiki,
    server: AiMemoryServer,
    workspace: WorkspaceId,
    project: ProjectId,
}

async fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let workspace = store
        .writer
        .get_or_create_workspace("default")
        .await
        .unwrap();
    let project = store
        .writer
        .get_or_create_project(workspace, "scratch", None)
        .await
        .unwrap();
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).unwrap();
    let server = AiMemoryServer::new(
        store.reader.clone(),
        store.writer.clone(),
        workspace,
        project,
    );
    Fixture {
        _tmp: tmp,
        store,
        wiki,
        server,
        workspace,
        project,
    }
}

fn choice_config(base_url: &str, timeout_secs: u64) -> Config {
    Config {
        reranker: Some("decisions-choice".into()),
        llm_model: Some("gpt-6-luna".into()),
        llm_base_url: Some(base_url.into()),
        rerank_timeout_secs: timeout_secs,
        runtime_env: RuntimeEnv::with_openai_api_key_for_tests(SENTINEL),
        ..Config::default()
    }
}

fn configure(
    config: &Config,
    fixture: Fixture,
    health: &ProviderHealth,
) -> Result<ConsolidatorSetup> {
    configure_consolidator(
        config,
        fixture.server,
        &fixture.store,
        &fixture.wiki,
        fixture.workspace,
        fixture.project,
        health,
    )
}

async fn rank(stage: &ai_memory_llm::RerankStage) -> Vec<String> {
    stage
        .apply(
            "which page answers the query",
            ["a", "b", "c"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<String>>(),
            3,
            stage.timeout(),
            |id: &String| RerankCandidate {
                id: id.clone(),
                title: format!("Title {id}"),
                snippet: format!("Text {id}"),
            },
            |_, _| {},
        )
        .await
}

async fn ranked_with(reply: Reply, timeout_secs: u64) -> (Vec<String>, usize) {
    let (url, seen) = responder(reply).await;
    let health = ProviderHealth::default();
    let setup = configure(&choice_config(&url, timeout_secs), fixture().await, &health)
        .expect("decisions-choice with a key and a model must configure");
    let stage = setup
        .server
        .rerank_stage()
        .expect("decisions-choice must install a rerank stage");
    let order = rank(&stage).await;
    let requests = seen.lock().unwrap().len();
    (order, requests)
}

#[tokio::test]
async fn decisions_choice_configured_server_reorders_through_loopback_decisions() {
    let (url, seen) = responder(Reply::Prefer(vec![("c", 0.7), ("b", 0.2), ("a", 0.1)])).await;
    let health = ProviderHealth::default();
    let setup = configure(&choice_config(&url, 20), fixture().await, &health)
        .expect("decisions-choice with a key and a model must configure");
    assert!(
        setup.llm_providers.default.is_none(),
        "decisions-choice must not need a generative provider"
    );
    let stage = setup
        .server
        .rerank_stage()
        .expect("decisions-choice must install a rerank stage");
    assert_eq!(stage.reranker().name(), "decisions");
    assert_eq!(stage.reranker().model(), "gpt-6-luna");
    assert_eq!(stage.timeout(), Duration::from_secs(20));

    assert_eq!(rank(&stage).await, ["c", "b", "a"]);

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one Decisions request per eligible query");
    let (authorization, body) = &seen[0];
    assert!(
        authorization.is_none(),
        "a loopback destination must not receive the API key"
    );
    assert_eq!(body["model"], "gpt-6-luna");
    let questions = body["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0]["type"], "choice");
    let choices: Vec<&str> = questions[0]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| choice["value"].as_str().unwrap())
        .collect();
    assert_eq!(choices, ["a", "b", "c"]);

    let snapshot = health.snapshot();
    let row = snapshot
        .llm_workloads
        .iter()
        .find(|row| row.workload == LlmWorkload::Rerank)
        .expect("the rerank workload row must record the Decisions call");
    assert_eq!((row.calls, row.successes, row.errors), (1, 1, 0));
}

#[tokio::test]
async fn rerank_overfetch_reaches_the_configured_stage() {
    let config = Config {
        rerank_overfetch: 2,
        ..choice_config("http://127.0.0.1:9", 20)
    };
    let setup = configure(&config, fixture().await, &ProviderHealth::default()).unwrap();
    assert_eq!(setup.server.rerank_stage().unwrap().fetch_limit(4), 8);
}

#[tokio::test]
async fn rerank_candidate_chars_reaches_a_rerank_api_stage() {
    let config = Config {
        rerank_candidate_chars: Some(2_000),
        rerank_candidate_window: true,
        ..endpoint_config(
            "rerank-api",
            "http://127.0.0.1:9/v2/rerank".into(),
            "rerank-v3.5",
        )
    };
    let setup = configure(&config, fixture().await, &ProviderHealth::default()).unwrap();
    let stage = setup.server.rerank_stage().unwrap();
    assert_eq!(stage.candidate_chars(), Some(2_000));
    assert!(stage.candidate_window());
}

/// A backend with a fixed 600-byte snippet budget must keep receiving the FTS
/// snippet: a body prefix cut to 600 bytes would replace the matched window
/// with the page's opening.
#[tokio::test]
async fn rerank_candidate_chars_is_ignored_by_a_fixed_budget_backend() {
    let config = Config {
        rerank_candidate_chars: Some(2_000),
        rerank_candidate_window: true,
        ..choice_config("http://127.0.0.1:9", 20)
    };
    let setup = configure(&config, fixture().await, &ProviderHealth::default()).unwrap();
    let stage = setup.server.rerank_stage().unwrap();
    assert_eq!(stage.candidate_chars(), None);
    assert!(!stage.candidate_window());
}

#[tokio::test]
async fn decisions_choice_waits_for_the_configured_foreground_slot() {
    let arrived = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let (url, seen) = responder(Reply::HeldPrefer {
        arrived: arrived.clone(),
        release: release.clone(),
    })
    .await;
    let health = ProviderHealth::default();
    let config = Config {
        llm_max_concurrent: 1,
        ..choice_config(&url, 20)
    };
    let setup = configure(&config, fixture().await, &health).unwrap();
    let stage = setup.server.rerank_stage().unwrap();
    let first_stage = stage.clone();
    let first = tokio::spawn(async move { rank(&first_stage).await });
    tokio::time::timeout(Duration::from_secs(5), arrived.notified())
        .await
        .expect("first request reached the provider");

    let second = tokio::spawn(async move { rank(&stage).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            assert_eq!(
                seen.lock().unwrap().len(),
                1,
                "provider exceeded one concurrent call"
            );
            if let Some(slots) = health.snapshot().llm_scheduler
                && slots.waiting_foreground == 1
            {
                assert_eq!(slots.in_flight_foreground, 1);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("second request queued behind the first");

    release.add_permits(2);
    assert_eq!(first.await.unwrap(), ["c", "b", "a"]);
    assert_eq!(second.await.unwrap(), ["c", "b", "a"]);
    assert_eq!(seen.lock().unwrap().len(), 2);
    let slots = health.snapshot().llm_scheduler.unwrap();
    assert_eq!(
        (slots.in_flight_foreground, slots.waiting_foreground),
        (0, 0)
    );
}

#[tokio::test]
async fn decisions_choice_failed_or_refused_answer_keeps_local_order_without_retry() {
    for reply in [Reply::Status(500), Reply::Status(429), Reply::Refusal] {
        let (order, requests) = ranked_with(reply, 20).await;
        assert_eq!(order, ["a", "b", "c"]);
        assert_eq!(requests, 1, "a failed answer must not be retried");
    }
}

#[tokio::test]
async fn decisions_choice_slow_answer_keeps_local_order() {
    let (order, requests) = ranked_with(
        Reply::SlowPrefer(
            Duration::from_secs(2),
            vec![("c", 0.7), ("b", 0.2), ("a", 0.1)],
        ),
        1,
    )
    .await;
    assert_eq!(order, ["a", "b", "c"]);
    assert_eq!(requests, 1);
}

#[tokio::test]
async fn decisions_choice_requires_key_and_model_before_any_send() {
    let (url, seen) = responder(Reply::Prefer(vec![("c", 0.7), ("b", 0.2), ("a", 0.1)])).await;
    let without_key = Config {
        runtime_env: RuntimeEnv::default(),
        ..choice_config(&url, 20)
    };
    let without_model = Config {
        llm_model: None,
        ..choice_config(&url, 20)
    };
    for config in [without_key, without_model] {
        let error = match configure(&config, fixture().await, &ProviderHealth::default()) {
            Ok(_) => panic!("decisions-choice without a key or a model must refuse startup"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains(SELECTOR_ERROR), "unexpected error: {error}");
        assert!(
            !error.contains(SENTINEL),
            "the error must not carry the key"
        );
    }
    assert_eq!(seen.lock().unwrap().len(), 0);
}

#[test]
fn decisions_choice_selector_is_explicit_and_case_insensitive() {
    for value in ["decisions-choice", "DECISIONS-CHOICE", " Decisions-Choice "] {
        let config = Config {
            reranker: Some(value.into()),
            ..Config::default()
        };
        assert!(config.reranker_choice().is_ok(), "{value}");
    }
    let config = Config {
        reranker: Some("decisions-score".into()),
        ..Config::default()
    };
    assert!(config.reranker_choice().is_err());
}

#[tokio::test]
async fn local_reranker_selector_refuses_missing_or_tampered_weights_at_startup() {
    let f = fixture().await;
    let missing_cfg = Config {
        data_dir: f._tmp.path().to_path_buf(),
        reranker: Some("local".into()),
        ..Config::default()
    };
    let missing_err = match configure(&missing_cfg, f, &ProviderHealth::default()) {
        Ok(_) => panic!("missing hs-rerank-1 files must fail serve startup"),
        Err(err) => format!("{err:#}"),
    };
    assert!(missing_err.contains("hs-rerank-1"), "{missing_err}");

    let f2 = fixture().await;
    let model_dir = f2._tmp.path().join("models/hs-rerank-1");
    std::fs::create_dir_all(&model_dir).unwrap();
    for (name, _) in ai_memory_llm::HS_RERANK_1_FILES {
        std::fs::write(model_dir.join(name), b"tampered").unwrap();
    }
    let tampered_cfg = Config {
        data_dir: f2._tmp.path().to_path_buf(),
        reranker: Some("hs-rerank-1".into()),
        ..Config::default()
    };
    let tampered_err = match configure(&tampered_cfg, f2, &ProviderHealth::default()) {
        Ok(_) => panic!("tampered hs-rerank-1 files must fail serve startup"),
        Err(err) => format!("{err:#}"),
    };
    assert!(tampered_err.contains("does not match"), "{tampered_err}");
}

const GATEWAY_SENTINEL: &str = "SYNTHETIC_GATEWAY_CREDENTIAL_SENTINEL";

/// Loopback stand-in for a Cohere-shaped `POST /v2/rerank`.
async fn rerank_api_responder() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let recorded = seen.clone();
    let app = axum::Router::new().route(
        "/v2/rerank",
        axum::routing::post(
            move |headers: HeaderMap, body: axum::Json<serde_json::Value>| {
                let recorded = recorded.clone();
                async move {
                    let authorization = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .map(|value| value.to_str().unwrap_or_default().to_owned());
                    recorded.lock().unwrap().push((authorization, body.0));
                    axum::Json(serde_json::json!({"results": [
                        {"index": 2, "relevance_score": 0.9},
                        {"index": 1, "relevance_score": 0.4},
                        {"index": 0, "relevance_score": 0.1},
                    ]}))
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}"), seen)
}

fn endpoint_config(reranker: &str, url: String, model: &str) -> Config {
    Config {
        reranker: Some(reranker.into()),
        rerank_endpoint: crate::config::RerankEndpointSettings {
            url: Some(url),
            model: Some(model.into()),
            api_key_env: Some("GATEWAY_TEST_KEY".into()),
        },
        // The ambient OpenAI key is present on purpose: it must never be sent.
        runtime_env: RuntimeEnv::with_process_env_for_tests(&[(
            "GATEWAY_TEST_KEY",
            GATEWAY_SENTINEL,
        )])
        .and_openai_api_key_for_tests(SENTINEL),
        ..Config::default()
    }
}

/// #2764, adversarial: the rerank-api backend sends only the credential
/// `[rerank_endpoint].api_key_env` names, never OPENAI_API_KEY.
#[tokio::test]
async fn rerank_api_configured_server_reorders_with_only_the_named_credential() {
    let (url, seen) = rerank_api_responder().await;
    let health = ProviderHealth::default();
    let config = endpoint_config("rerank-api", format!("{url}/v2/rerank"), "rerank-v3.5");
    let setup = configure(&config, fixture().await, &health).unwrap();
    assert!(setup.llm_providers.default.is_none());
    let stage = setup.server.rerank_stage().unwrap();
    assert_eq!(stage.reranker().name(), "rerank-api");
    assert_eq!(stage.reranker().model(), "rerank-v3.5");
    assert_eq!(rank(&stage).await, ["c", "b", "a"]);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].0.as_deref(),
        Some(format!("Bearer {GATEWAY_SENTINEL}").as_str())
    );
    assert_eq!(seen[0].1["model"], "rerank-v3.5");
    assert_eq!(seen[0].1["top_n"], 3);
    let snapshot = health.snapshot();
    let row = snapshot
        .llm_workloads
        .iter()
        .find(|row| row.workload == LlmWorkload::Rerank)
        .unwrap();
    assert_eq!((row.calls, row.successes, row.errors), (1, 1, 0));
}

#[tokio::test]
async fn rerank_api_refuses_startup_without_an_explicit_endpoint() {
    let mut without_endpoint = endpoint_config("rerank-api", String::new(), "m");
    without_endpoint.rerank_endpoint = crate::config::RerankEndpointSettings::default();
    let without_url = endpoint_config("rerank-api", String::new(), "m");
    let remote_without_key = Config {
        rerank_endpoint: crate::config::RerankEndpointSettings {
            url: Some("https://rerank.example/v2/rerank".into()),
            model: Some("m".into()),
            api_key_env: None,
        },
        ..endpoint_config("rerank-api", String::new(), "m")
    };
    let plain_http_remote =
        endpoint_config("rerank-api", "http://rerank.example/v2/rerank".into(), "m");
    for (config, needle) in [
        (without_endpoint, "requires [rerank_endpoint]"),
        (without_url, "rerank_endpoint.url is missing"),
        (remote_without_key, "requires a credential"),
        (plain_http_remote, "invalid rerank endpoint"),
    ] {
        let error = match configure(&config, fixture().await, &ProviderHealth::default()) {
            Ok(_) => panic!("rerank-api without an explicit endpoint must refuse startup"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains(needle), "{error}");
        assert!(!error.contains(SENTINEL) && !error.contains(GATEWAY_SENTINEL));
    }
}

/// #2765, adversarial: with `[rerank_endpoint]`, decisions-choice calls the
/// configured gateway path with only the named credential, never
/// OPENAI_API_KEY, needs no `llm_model`, and accepts a resolved model name.
#[tokio::test]
async fn decisions_choice_gateway_sends_only_the_named_credential() {
    let (url, seen) = responder(Reply::Prefer(vec![("c", 0.7), ("b", 0.2), ("a", 0.1)])).await;
    let config = endpoint_config(
        "decisions-choice",
        format!("{url}/v1/decisions"),
        "gateway/luna-alias",
    );
    let setup = configure(&config, fixture().await, &ProviderHealth::default()).unwrap();
    let stage = setup.server.rerank_stage().unwrap();
    assert_eq!(stage.reranker().name(), "decisions");
    assert_eq!(stage.reranker().model(), "gateway/luna-alias");
    assert_eq!(rank(&stage).await, ["c", "b", "a"]);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].0.as_deref(),
        Some(format!("Bearer {GATEWAY_SENTINEL}").as_str())
    );
    assert_eq!(seen[0].1["model"], "gateway/luna-alias");
}

#[tokio::test]
async fn rerank_endpoint_is_ignored_when_no_direct_reranker_uses_it() {
    let mut config = endpoint_config("llm", "http://rerank.example/x".into(), "m");
    config.reranker = None;
    config.rerank_endpoint.api_key_env = Some("ABSENT_RERANK_KEY".into());
    let setup = configure(&config, fixture().await, &ProviderHealth::default()).unwrap();
    assert!(setup.server.rerank_stage().is_none());
}

const GEMINI_SENTINEL: &str = "SYNTHETIC_GEMINI_API_KEY_SENTINEL";

/// Loopback stand-in for `POST /v1beta/decisions` (Gemini Decisions `score`).
async fn gemini_decisions_responder() -> (String, Seen) {
    gemini_decisions_responder_failing(&[]).await
}

/// Like `gemini_decisions_responder`, except that a request whose
/// `x-goog-api-key` appears in `failing` gets that status and `{}`, so a test
/// can fail one key and let another answer.
async fn gemini_decisions_responder_failing(failing: &[(&str, u16)]) -> (String, Seen) {
    let failing: Vec<(String, u16)> = failing
        .iter()
        .map(|(key, status)| ((*key).to_owned(), *status))
        .collect();
    let seen: Seen = Arc::default();
    let recorded = seen.clone();
    let app = axum::Router::new().route(
        "/v1beta/decisions",
        axum::routing::post(
            move |headers: HeaderMap, body: axum::Json<serde_json::Value>| {
                let recorded = recorded.clone();
                let failing = failing.clone();
                async move {
                    let api_key = headers
                        .get("x-goog-api-key")
                        .map(|value| value.to_str().unwrap_or_default().to_owned());
                    assert!(
                        headers.get(axum::http::header::AUTHORIZATION).is_none(),
                        "Gemini Decisions must authenticate via x-goog-api-key, not Authorization"
                    );
                    let status = failing
                        .iter()
                        .find(|(key, _)| api_key.as_deref() == Some(key.as_str()))
                        .map(|(_, status)| *status);
                    recorded.lock().unwrap().push((api_key, body.0));
                    if let Some(status) = status {
                        return (
                            StatusCode::from_u16(status).unwrap(),
                            axum::Json(serde_json::json!({})),
                        )
                            .into_response();
                    }
                    axum::Json(serde_json::json!({
                        "answers": {
                            "c1": {
                                "type": "score",
                                "score": 0.3,
                                "confidence": 0.9,
                                "probabilities": { "0": 0.75, "1": 0.20, "2": 0.05, "3": 0.0 }
                            },
                            "c2": {
                                "type": "score",
                                "score": 1.2,
                                "confidence": 0.6,
                                "probabilities": { "0": 0.10, "1": 0.60, "2": 0.30, "3": 0.0 }
                            },
                            "c3": {
                                "type": "score",
                                "score": 2.7,
                                "confidence": 0.8,
                                "probabilities": { "0": 0.0, "1": 0.05, "2": 0.20, "3": 0.75 }
                            }
                        },
                        "usage": {
                            "total_input_tokens": 210,
                            "total_output_tokens": 0,
                            "total_tokens": 210
                        }
                    }))
                    .into_response()
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}"), seen)
}

#[tokio::test]
async fn gemini_decisions_direct_requires_key_and_uses_default_model_without_generative_provider() {
    let missing_key = Config {
        reranker: Some("gemini-decisions".into()),
        runtime_env: RuntimeEnv::with_openai_api_key_for_tests(SENTINEL),
        ..Config::default()
    };
    let error = match configure(&missing_key, fixture().await, &ProviderHealth::default()) {
        Ok(_) => panic!("gemini-decisions without GEMINI_API_KEY must refuse startup"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        error.contains(
            "AI_MEMORY_RERANKER=gemini-decisions requires GEMINI_API_KEY or GOOGLE_API_KEY"
        ),
        "unexpected error: {error}"
    );
    assert!(!error.contains(SENTINEL));

    // Ambient generative llm_model / llm_base_url do not break or override
    // direct gemini-decisions (which targets gemini-decision-1 on Gemini).
    let configured = Config {
        reranker: Some("gemini-decisions".into()),
        llm_model: Some("gemini-4-hydrogen".into()),
        llm_base_url: Some("http://127.0.0.1:11434/v1".into()),
        rerank_timeout_secs: 15,
        runtime_env: RuntimeEnv::with_gemini_api_key_for_tests(GEMINI_SENTINEL),
        ..Config::default()
    };
    let setup = configure(&configured, fixture().await, &ProviderHealth::default()).expect(
        "gemini-decisions with GEMINI_API_KEY must configure without a generative provider",
    );
    assert!(setup.llm_providers.default.is_none());
    let stage = setup
        .server
        .rerank_stage()
        .expect("gemini-decisions must install a rerank stage");
    assert_eq!(stage.reranker().name(), "gemini-decisions");
    assert_eq!(
        stage.reranker().model(),
        ai_memory_llm::GEMINI_DECISIONS_DEFAULT_MODEL
    );
    assert_eq!(stage.timeout(), Duration::from_secs(15));

    // Coexistence with an active generative LLM provider (both Gemini chat
    // with a different model and a local openai-compat endpoint): the
    // generative provider builds normally while direct gemini-decisions stays
    // pinned to gemini-decision-1.
    let with_gemini_chat = Config {
        reranker: Some("gemini-decisions".into()),
        llm_provider: Some("gemini".into()),
        llm_model: Some("gemini-4-hydrogen".into()),
        runtime_env: RuntimeEnv::with_gemini_api_key_for_tests(GEMINI_SENTINEL),
        ..Config::default()
    };
    let setup = configure(
        &with_gemini_chat,
        fixture().await,
        &ProviderHealth::default(),
    )
    .expect("gemini-decisions must coexist with llm_provider=gemini");
    assert_eq!(
        setup.llm_providers.default.as_ref().unwrap().model(),
        "gemini-4-hydrogen"
    );
    assert_eq!(
        setup.server.rerank_stage().unwrap().reranker().model(),
        ai_memory_llm::GEMINI_DECISIONS_DEFAULT_MODEL
    );

    let with_ollama = Config {
        reranker: Some("gemini-decisions".into()),
        llm_provider: Some("openai-compat".into()),
        llm_model: Some("qwen3:8b".into()),
        llm_base_url: Some("http://127.0.0.1:11434/v1".into()),
        runtime_env: RuntimeEnv::with_gemini_api_key_for_tests(GEMINI_SENTINEL),
        ..Config::default()
    };
    let setup = configure(&with_ollama, fixture().await, &ProviderHealth::default())
        .expect("gemini-decisions must coexist with llm_provider=openai-compat");
    assert_eq!(
        setup.llm_providers.default.as_ref().unwrap().model(),
        "qwen3:8b"
    );
    assert_eq!(
        setup.server.rerank_stage().unwrap().reranker().model(),
        ai_memory_llm::GEMINI_DECISIONS_DEFAULT_MODEL
    );
}

/// Adversarial: with `[rerank_endpoint]`, gemini-decisions calls the configured
/// gateway path with only the named credential in `x-goog-api-key`, never
/// `GEMINI_API_KEY` or `OPENAI_API_KEY`.
#[tokio::test]
async fn gemini_decisions_gateway_reorders_with_only_the_named_x_goog_api_key() {
    let (url, seen) = gemini_decisions_responder().await;
    let health = ProviderHealth::default();
    let mut config = endpoint_config(
        "gemini-decisions",
        format!("{url}/v1beta/decisions"),
        "gateway/gemini-decision-alias",
    );
    config.runtime_env = config
        .runtime_env
        .and_gemini_api_key_for_tests(GEMINI_SENTINEL);
    let setup = configure(&config, fixture().await, &health).unwrap();
    assert!(setup.llm_providers.default.is_none());
    let stage = setup.server.rerank_stage().unwrap();
    assert_eq!(stage.reranker().name(), "gemini-decisions");
    assert_eq!(stage.reranker().model(), "gateway/gemini-decision-alias");
    assert_eq!(rank(&stage).await, ["c", "b", "a"]);

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0.as_deref(), Some(GATEWAY_SENTINEL));
    assert_eq!(seen[0].1["model"], "gateway/gemini-decision-alias");
    assert_eq!(seen[0].1["questions"].as_object().unwrap().len(), 3);

    let snapshot = health.snapshot();
    let row = snapshot
        .llm_workloads
        .iter()
        .find(|row| row.workload == LlmWorkload::Rerank)
        .unwrap();
    assert_eq!((row.calls, row.successes, row.errors), (1, 1, 0));
    assert_eq!(
        (
            row.reported_input_tokens,
            row.reported_output_tokens,
            row.usage_reported_calls
        ),
        (210, 0, 1)
    );
}

#[tokio::test]
async fn gemini_decisions_gateway_refuses_unsafe_endpoints_without_leaking_keys() {
    let remote_without_key = Config {
        rerank_endpoint: crate::config::RerankEndpointSettings {
            url: Some("https://gateway.example/v1beta/decisions".into()),
            model: Some("gemini-decision-1".into()),
            api_key_env: None,
        },
        ..endpoint_config("gemini-decisions", String::new(), "gemini-decision-1")
    };
    let plain_http_remote = endpoint_config(
        "gemini-decisions",
        "http://gateway.example/v1beta/decisions".into(),
        "gemini-decision-1",
    );
    for (config, needle) in [
        (remote_without_key, "requires a credential"),
        (plain_http_remote, "invalid rerank endpoint"),
    ] {
        let error = match configure(&config, fixture().await, &ProviderHealth::default()) {
            Ok(_) => panic!("unsafe gemini-decisions gateway must refuse startup"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains(needle), "{error}");
        assert!(
            !error.contains(SENTINEL)
                && !error.contains(GATEWAY_SENTINEL)
                && !error.contains(GEMINI_SENTINEL)
        );
    }
}

/// Captures the warnings `configure_consolidator` logs on this thread.
#[derive(Clone, Default)]
struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl CapturedLog {
    fn install(&self) -> tracing::subscriber::DefaultGuard {
        let writer = self.clone();
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        )
    }

    fn lines_about_the_model_key(&self) -> Vec<String> {
        self.lines_mentioning("gemini_decisions_model")
    }

    fn lines_mentioning(&self, needle: &str) -> Vec<String> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.contains(needle))
            .map(str::to_owned)
            .collect()
    }
}

fn direct_gemini_config(model: Option<&str>) -> Config {
    Config {
        reranker: Some("gemini-decisions".into()),
        gemini_decisions_model: model.map(str::to_owned),
        runtime_env: RuntimeEnv::with_gemini_api_key_for_tests(GEMINI_SENTINEL),
        ..Config::default()
    }
}

/// The direct path sends `gemini_decisions_model` when set and keeps
/// `gemini-decision-1` when unset; neither case warns.
#[tokio::test]
async fn gemini_decisions_direct_uses_the_configured_model_and_keeps_the_default() {
    assert_eq!(
        ai_memory_llm::GEMINI_DECISIONS_DEFAULT_MODEL,
        "gemini-decision-1",
        "the built-in default must not move without a maintainer decision"
    );
    for (model, expected) in [
        (Some("gemini-decision-2"), "gemini-decision-2"),
        (None, "gemini-decision-1"),
    ] {
        let fixture = fixture().await;
        let log = CapturedLog::default();
        let guard = log.install();
        let setup = configure(
            &direct_gemini_config(model),
            fixture,
            &ProviderHealth::default(),
        )
        .expect("direct gemini-decisions with a key must configure");
        drop(guard);
        let stage = setup.server.rerank_stage().unwrap();
        assert_eq!(stage.reranker().name(), "gemini-decisions");
        assert_eq!(stage.reranker().model(), expected, "{model:?}");
        assert!(
            log.lines_about_the_model_key().is_empty(),
            "{:?}",
            log.lines_about_the_model_key()
        );
    }
}

/// Adversarial: with `[rerank_endpoint]`, the gateway's model and credential
/// win over `gemini_decisions_model` and `GEMINI_API_KEY`; the ignored key is
/// reported once at startup.
#[tokio::test]
async fn gemini_decisions_gateway_ignores_the_model_key_with_a_warning() {
    let (url, seen) = gemini_decisions_responder().await;
    let mut config = endpoint_config(
        "gemini-decisions",
        format!("{url}/v1beta/decisions"),
        "gateway/gemini-decision-alias",
    );
    config.gemini_decisions_model = Some("gemini-decision-2".into());
    config.runtime_env = config
        .runtime_env
        .and_gemini_api_key_for_tests(GEMINI_SENTINEL);
    let fixture = fixture().await;
    let log = CapturedLog::default();
    let guard = log.install();
    let setup = configure(&config, fixture, &ProviderHealth::default()).unwrap();
    drop(guard);

    let warnings = log.lines_about_the_model_key();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("WARN")
            && warnings[0].contains("[rerank_endpoint] is configured")
            && warnings[0].contains("rerank_endpoint.model is sent instead"),
        "{warnings:?}"
    );

    let stage = setup.server.rerank_stage().unwrap();
    assert_eq!(stage.reranker().model(), "gateway/gemini-decision-alias");
    assert_eq!(rank(&stage).await, ["c", "b", "a"]);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0.as_deref(), Some(GATEWAY_SENTINEL));
    assert_eq!(seen[0].1["model"], "gateway/gemini-decision-alias");
}

/// Any reranker other than `gemini-decisions` (or none) ignores the key with
/// a startup warning, like `rerank_llm_format` under a non-`llm` reranker.
#[tokio::test]
async fn gemini_decisions_model_is_ignored_with_a_warning_by_other_rerankers() {
    for reranker in [Some("decisions-choice"), None] {
        let config = Config {
            reranker: reranker.map(str::to_owned),
            gemini_decisions_model: Some("gemini-decision-2".into()),
            ..choice_config("http://127.0.0.1:9", 20)
        };
        let fixture = fixture().await;
        let log = CapturedLog::default();
        let guard = log.install();
        let setup = configure(&config, fixture, &ProviderHealth::default()).unwrap();
        drop(guard);
        if let Some(stage) = setup.server.rerank_stage() {
            assert_eq!(stage.reranker().model(), "gpt-6-luna");
        }
        let warnings = log.lines_about_the_model_key();
        assert_eq!(warnings.len(), 1, "{reranker:?}: {warnings:?}");
        assert!(
            warnings[0].contains("reranker is not `gemini-decisions`; it is ignored"),
            "{reranker:?}: {warnings:?}"
        );
    }
}

const GEMINI_FALLBACK_SENTINEL: &str = "SYNTHETIC_GEMINI_FALLBACK_KEY_SENTINEL";

/// A gateway whose `rerank_endpoint.api_key_env` credential is
/// `GATEWAY_SENTINEL`, with `listed` as the fallback key variables. The
/// ambient Gemini and OpenAI keys are present on purpose: neither may be sent.
fn gemini_gateway_with_fallback_keys(url: &str, listed: &[&str]) -> Config {
    Config {
        gemini_decisions_fallback_api_key_envs: listed
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
        runtime_env: RuntimeEnv::with_process_env_for_tests(&[
            ("GATEWAY_TEST_KEY", GATEWAY_SENTINEL),
            ("GEMINI_FALLBACK_TEST_KEY", GEMINI_FALLBACK_SENTINEL),
        ])
        .and_openai_api_key_for_tests(SENTINEL)
        .and_gemini_api_key_for_tests(GEMINI_SENTINEL),
        ..endpoint_config(
            "gemini-decisions",
            format!("{url}/v1beta/decisions"),
            "gateway/gemini-decision-alias",
        )
    }
}

/// Adversarial: when the `rerank_endpoint.api_key_env` credential fails in a
/// way another key can answer, the same search moves to the listed key on the
/// same gateway. The ambient `GEMINI_API_KEY` and `OPENAI_API_KEY` are never
/// sent, and health records one rerank call.
#[tokio::test]
async fn gemini_decisions_gateway_falls_back_to_the_listed_keys_without_ambient_keys() {
    let (url, seen) = gemini_decisions_responder_failing(&[(GATEWAY_SENTINEL, 429)]).await;
    let health = ProviderHealth::default();
    let config = gemini_gateway_with_fallback_keys(&url, &["GEMINI_FALLBACK_TEST_KEY"]);
    let setup = configure(&config, fixture().await, &health).unwrap();
    let stage = setup.server.rerank_stage().unwrap();
    assert_eq!(rank(&stage).await, ["c", "b", "a"]);

    let keys: Vec<Option<String>> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|(key, _)| key.clone())
        .collect();
    for ambient in [GEMINI_SENTINEL, SENTINEL] {
        assert!(
            !keys.contains(&Some(ambient.to_owned())),
            "an ambient key reached the gateway: {keys:?}"
        );
    }
    assert_eq!(
        keys,
        [GATEWAY_SENTINEL, GEMINI_FALLBACK_SENTINEL].map(|key| Some(key.to_owned()))
    );

    let snapshot = health.snapshot();
    let row = snapshot
        .llm_workloads
        .iter()
        .find(|row| row.workload == LlmWorkload::Rerank)
        .unwrap();
    assert_eq!((row.calls, row.successes, row.errors), (1, 1, 0));
}

/// A listed variable that is unset stops startup on the direct path and on a
/// gateway, naming the variable and never a key; with every listed variable
/// set, both paths start.
#[tokio::test]
async fn gemini_decisions_fallback_keys_refuse_startup_when_a_listed_variable_is_unset() {
    let listed = ["GEMINI_FALLBACK_TEST_KEY", "GEMINI_FALLBACK_UNSET"];
    let gateway = gemini_gateway_with_fallback_keys("http://127.0.0.1:9", &listed);
    let direct = Config {
        rerank_endpoint: crate::config::RerankEndpointSettings::default(),
        ..gemini_gateway_with_fallback_keys("http://127.0.0.1:9", &listed)
    };
    for config in [gateway, direct] {
        let error = match configure(&config, fixture().await, &ProviderHealth::default()) {
            Ok(_) => panic!("an unset fallback key variable must refuse startup"),
            Err(error) => format!("{error:#}"),
        };
        assert!(
            error.contains("gemini_decisions_fallback_api_key_envs names GEMINI_FALLBACK_UNSET"),
            "{error}"
        );
        for secret in [
            GATEWAY_SENTINEL,
            GEMINI_FALLBACK_SENTINEL,
            GEMINI_SENTINEL,
            SENTINEL,
        ] {
            assert!(!error.contains(secret), "{error}");
        }

        let all_set = Config {
            gemini_decisions_fallback_api_key_envs: vec![listed[0].to_owned()],
            ..config
        };
        let setup = configure(&all_set, fixture().await, &ProviderHealth::default())
            .expect("fallback keys whose variables are set must start");
        assert_eq!(
            setup.server.rerank_stage().unwrap().reranker().name(),
            "gemini-decisions"
        );
    }
}

/// Adversarial: a loopback gateway without `rerank_endpoint.api_key_env` gets
/// no credential, and fallback keys would start sending it one, so they refuse
/// startup; without them the same gateway starts.
#[tokio::test]
async fn gemini_decisions_fallback_keys_refuse_startup_with_a_keyless_gateway() {
    let mut config =
        gemini_gateway_with_fallback_keys("http://127.0.0.1:9", &["GEMINI_FALLBACK_TEST_KEY"]);
    config.rerank_endpoint.api_key_env = None;
    let error = match configure(&config, fixture().await, &ProviderHealth::default()) {
        Ok(_) => panic!("fallback keys on a keyless gateway must refuse startup"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        error.contains("Gemini Decisions fallback API keys need a primary credential"),
        "{error}"
    );
    for secret in [
        GATEWAY_SENTINEL,
        GEMINI_FALLBACK_SENTINEL,
        GEMINI_SENTINEL,
        SENTINEL,
    ] {
        assert!(!error.contains(secret), "{error}");
    }

    config.gemini_decisions_fallback_api_key_envs.clear();
    configure(&config, fixture().await, &ProviderHealth::default())
        .expect("a keyless loopback gateway without fallback keys must start");
}

/// Any reranker other than `gemini-decisions` (or none) ignores the list with
/// one startup warning and never reads the variables it names, so an unset
/// one stops nothing.
#[tokio::test]
async fn gemini_decisions_fallback_keys_are_ignored_with_a_warning_by_other_rerankers() {
    for reranker in [Some("decisions-choice"), None] {
        let config = Config {
            reranker: reranker.map(str::to_owned),
            gemini_decisions_fallback_api_key_envs: vec!["GEMINI_FALLBACK_UNSET".into()],
            ..choice_config("http://127.0.0.1:9", 20)
        };
        let fixture = fixture().await;
        let log = CapturedLog::default();
        let guard = log.install();
        let setup = configure(&config, fixture, &ProviderHealth::default())
            .expect("an ignored fallback key list must not stop startup");
        drop(guard);
        if let Some(stage) = setup.server.rerank_stage() {
            assert_eq!(stage.reranker().model(), "gpt-6-luna");
        }
        let warnings = log.lines_mentioning("gemini_decisions_fallback_api_key_envs");
        assert_eq!(warnings.len(), 1, "{reranker:?}: {warnings:?}");
        assert!(
            warnings[0].contains("WARN")
                && warnings[0].contains("reranker is not `gemini-decisions`; it is ignored"),
            "{reranker:?}: {warnings:?}"
        );
    }
}
