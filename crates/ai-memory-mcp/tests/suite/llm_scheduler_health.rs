//! Adversarial multi-user integration tests for `providers.llm_scheduler` and
//! `providers.recent_runs` on `GET /admin/status` and `GET /health` (`/web/health`).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ai_memory_core::{ActiveProject, IngestMetrics};
use ai_memory_llm::{
    ChatRequest, ChatResponse, LlmError, LlmOperationId, LlmProvider, LlmProviders, LlmResult,
    LlmRunOutcome, LlmSchedulerConfig, LlmSlotScheduler, LlmSubject, LlmWorkload, ProviderHealth,
};
use ai_memory_mcp::auth::AuthState;
use ai_memory_mcp::{AdminState, BootstrapGate, McpMetrics, admin_router, require_dual_auth};
use ai_memory_store::{DecayParams, Store, TokenPepper};
use ai_memory_web::health::{HealthProbe, HealthSources, ProcessState};
use ai_memory_web::{Recall, WebMountSpec, split_web_routers};
use ai_memory_wiki::Wiki;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const ROOT_TOKEN: &str = "root-token-llm-scheduler-health";
const PLANTED_SECRET: &str = concat!("sk-", "secret-12345");

struct FixedProbe;

impl HealthProbe for FixedProbe {
    fn process_state(&self) -> ProcessState {
        ProcessState::default()
    }
}

struct MixedProvider {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl LlmProvider for MixedProvider {
    fn name(&self) -> &'static str {
        "openai"
    }

    fn model(&self) -> &str {
        "gpt-scheduler-test"
    }

    async fn complete(&self, _request: ChatRequest) -> LlmResult<ChatResponse> {
        match self.calls.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(ChatResponse {
                text: "private-answer-body".into(),
                usage: None,
                model: "gpt-scheduler-test".into(),
            }),
            1 => Err(LlmError::Provider {
                status: 429,
                body: format!("rate limit body {PLANTED_SECRET}"),
                retry_after: None,
            }),
            _ => Err(LlmError::Provider {
                status: 402,
                body: format!("Insufficient credits {PLANTED_SECRET}"),
                retry_after: None,
            }),
        }
    }

    async fn complete_structured_raw(
        &self,
        request: ChatRequest,
        _schema: Value,
    ) -> LlmResult<Value> {
        self.complete(request).await.map(|_| json!({"ok": true}))
    }
}

async fn send(router: &Router, req: Request<Body>) -> (StatusCode, String) {
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
    (status, String::from_utf8(bytes.to_vec()).expect("utf8"))
}

#[tokio::test]
async fn llm_scheduler_and_recent_runs_are_root_only_on_admin_status_and_health() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Store::open(tmp.path()).expect("store");
    let wiki = Wiki::new(tmp.path(), store.writer.clone()).expect("wiki");
    let pepper = TokenPepper::new("llm-scheduler-health-pepper");

    let provider_health = ProviderHealth::default();
    let scheduler = LlmSlotScheduler::new(LlmSchedulerConfig {
        max_concurrent: 4,
        max_background_per_project: 2,
    });
    let providers = provider_health.wrap_llm_providers_scheduled(
        LlmProviders {
            default: Some(Arc::new(MixedProvider {
                calls: AtomicUsize::new(0),
            })),
            overrides: HashMap::new(),
        },
        None,
        scheduler.clone(),
    );

    // Record 3 calls (Succeeded, RateLimited 429, QuotaExhausted 402) and hold 1 live
    // foreground slot so `in_flight_foreground == 1` is observable on both surfaces.
    let llm = providers.default.as_ref().expect("default provider");
    for (workload, proj) in [
        (LlmWorkload::QueryAnswer, "proj-alpha"),
        (LlmWorkload::Consolidation, "proj-beta"),
        (LlmWorkload::Dream, "proj-gamma"),
    ] {
        let _ = llm
            .complete_with_operation_id(
                ChatRequest::user_prompt("confidential-prompt-payload"),
                LlmOperationId::for_workload(workload).with_subject(LlmSubject {
                    workspace: Some("default".into()),
                    project: Some(proj.into()),
                    user: Some("alice".into()),
                }),
            )
            .await;
    }
    let _held_foreground = scheduler.acquire(LlmWorkload::Rerank, None).await;

    let ingest_metrics = Arc::new(IngestMetrics::default());
    let admin = admin_router(AdminState {
        compact_jobs: Default::default(),
        ingest_metrics: ingest_metrics.clone(),
        mcp_metrics: Arc::new(McpMetrics::default()),
        writer: store.writer.clone(),
        reader: store.reader.clone(),
        wiki: wiki.clone(),
        llm_providers: providers,
        auto_improve_require_approval: false,
        auto_improve_require_approval_prefixes: Vec::new(),
        auto_improve_review_config: Default::default(),
        embedder: None,
        provider_health: provider_health.clone(),
        decay_params: DecayParams::default(),
        contradiction_band_min: ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_LOW,
        contradiction_band_max: ai_memory_consolidate::DEFAULT_CONTRADICTION_SIM_HIGH,
        data_dir: tmp.path().to_path_buf(),
        db_path: store.db_path().to_path_buf(),
        bind: "127.0.0.1:49374".into(),
        home_dir: None,
        bootstrap_gate: BootstrapGate::default(),
        token_pepper: Some(pepper.clone()),
        active_project: ActiveProject::new(),
        scope_invalidator: None,
        trusted_proxy_identity: false,
    });

    let sources = Arc::new(HealthSources {
        ingest: ingest_metrics,
        providers: provider_health,
        probe: Arc::new(FixedProbe),
    });
    let web_root = split_web_routers(
        true,
        store.reader.clone(),
        wiki.clone(),
        WebMountSpec {
            enable_api: false,
            web_ui_dir: None,
            cors_origins: &[],
            web_slug: "",
            base_href: "/",
            base_path: "",
            trusted_proxy_identity: false,
            recall: Recall::default(),
            runtime: None,
            health: Some(sources.clone()),
        },
    )
    .expect("root web router")
    .protected;
    let web_prefixed = split_web_routers(
        true,
        store.reader.clone(),
        wiki,
        WebMountSpec {
            enable_api: false,
            web_ui_dir: None,
            cors_origins: &[],
            web_slug: "/web",
            base_href: "/web/",
            base_path: "",
            trusted_proxy_identity: false,
            recall: Recall::default(),
            runtime: None,
            health: Some(sources),
        },
    )
    .expect("prefixed web router")
    .protected;

    let auth_state = Arc::new(AuthState::new(Some(ROOT_TOKEN.to_owned())).with_multiuser(
        pepper,
        store.reader.clone(),
        store.writer.clone(),
    ));
    let router = admin
        .merge(web_root)
        .layer(axum::middleware::from_fn_with_state(
            auth_state.clone(),
            require_dual_auth,
        ));
    let prefixed_router = web_prefixed.layer(axum::middleware::from_fn_with_state(
        auth_state,
        require_dual_auth,
    ));

    // Create a non-root DB user and mint a real `aim_...` native API token.
    let (create_status, _) = send(
        &router,
        Request::builder()
            .method("POST")
            .uri("/admin/human-users")
            .header(header::AUTHORIZATION, format!("Bearer {ROOT_TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&json!({"username": "alice"})).unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(create_status, StatusCode::OK);

    let (cred_status, cred_body) = send(
        &router,
        Request::builder()
            .method("POST")
            .uri("/admin/api-credentials")
            .header(header::AUTHORIZATION, format!("Bearer {ROOT_TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&json!({"username": "alice", "label": "cli"})).unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(cred_status, StatusCode::OK, "{cred_body}");
    let cred_json: Value = serde_json::from_str(&cred_body).expect("cred json");
    let user_token = cred_json["token"].as_str().expect("token");
    assert!(user_token.starts_with("aim_"), "{user_token}");

    // 1. Adversarial: non-root DB user `aim_...` token is refused with 403 Forbidden
    // on `/admin/status`, `/health`, and `/web/health`, leaking zero scheduler/run data.
    for (target, uri) in [
        (&router, "/admin/status"),
        (&router, "/health"),
        (&prefixed_router, "/web/health"),
    ] {
        let (status, body) = send(
            target,
            Request::builder()
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {user_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "uri={uri} body={body}");
        for leaked in [
            "llm_scheduler",
            "recent_runs",
            "LLM scheduler and recent runs",
            "proj-alpha",
            "proj-beta",
            "quota-exhausted",
            PLANTED_SECRET,
        ] {
            assert!(
                !body.contains(leaked),
                "403 on {uri} leaked {leaked}: {body}"
            );
        }

        // Anonymous is refused with 401 Unauthorized.
        let (anon_status, _) = send(
            target,
            Request::builder().uri(uri).body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(anon_status, StatusCode::UNAUTHORIZED, "uri={uri}");
    }

    // 2. Positive control: root sees `providers.llm_scheduler` and `providers.recent_runs`
    // on `/admin/status` and `/health` (`/web/health`), with zero secret/prompt content.
    let (status, admin_body) = send(
        &router,
        Request::builder()
            .uri("/admin/status")
            .header(header::AUTHORIZATION, format!("Bearer {ROOT_TOKEN}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{admin_body}");
    let report: Value = serde_json::from_str(&admin_body).expect("status json");
    assert_eq!(report["providers"]["llm_scheduler"]["max_concurrent"], 4);
    assert_eq!(
        report["providers"]["llm_scheduler"]["max_background_per_project"],
        2
    );
    assert_eq!(
        report["providers"]["llm_scheduler"]["in_flight_foreground"],
        1
    );
    let runs = report["providers"]["recent_runs"]
        .as_array()
        .expect("recent_runs array");
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0]["workload"], "dream");
    assert_eq!(runs[0]["outcome"], LlmRunOutcome::QuotaExhausted.as_str());
    assert_eq!(runs[0]["status"], 402);
    assert_eq!(runs[1]["workload"], "consolidation");
    assert_eq!(runs[1]["outcome"], LlmRunOutcome::RateLimited.as_str());
    assert_eq!(runs[1]["status"], 429);
    assert_eq!(runs[2]["workload"], "query-answer");
    assert_eq!(runs[2]["priority"], "foreground");
    assert_eq!(runs[2]["outcome"], LlmRunOutcome::Succeeded.as_str());

    let runs_serialized = serde_json::to_string(runs).unwrap();
    for forbidden in [
        PLANTED_SECRET,
        "confidential-prompt-payload",
        "private-answer-body",
        "alice",
    ] {
        assert!(
            !runs_serialized.contains(forbidden),
            "recent_runs leaked {forbidden}: {runs_serialized}"
        );
    }

    for (target, uri) in [(&router, "/health"), (&prefixed_router, "/web/health")] {
        let (h_status, h_body) = send(
            target,
            Request::builder()
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {ROOT_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(h_status, StatusCode::OK, "uri={uri}");
        assert!(
            h_body.contains("LLM scheduler and recent runs"),
            "uri={uri} missing section:\n{h_body}"
        );
        assert!(
            h_body.contains("foreground 1 in flight, 0 waiting"),
            "uri={uri} missing foreground slot telemetry:\n{h_body}"
        );
        assert!(
            h_body.contains("1 succeeded, 1 rate-limited, 1 quota-exhausted, 0 failed"),
            "uri={uri} missing outcomes summary:\n{h_body}"
        );
        assert!(
            !h_body.contains(PLANTED_SECRET),
            "uri={uri} leaked secret:\n{h_body}"
        );
    }
}
