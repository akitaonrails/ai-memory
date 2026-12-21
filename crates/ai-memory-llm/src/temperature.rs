//! Optional operator temperature override.
//!
//! Some OpenAI-compatible providers accept only their default sampling
//! temperature - OpenAI's reasoning models reject anything else, and SubQ
//! requires exactly `1.0`. ai-memory's workloads pick their own values
//! (0.1 for auto-improvement, 0.2 for consolidation and bootstrap), so an
//! operator setting needs one place that rewrites every request instead of a
//! per-workload special case.

use std::sync::Arc;

use async_trait::async_trait;

use crate::error::LlmResult;
use crate::provider::LlmProvider;
use crate::types::{ChatRequest, ChatResponse, LlmOperationId, StructuredResponse};

/// Decorator that pins the sampling temperature of every chat request.
pub struct TemperatureOverride {
    inner: Arc<dyn LlmProvider>,
    temperature: f32,
}

impl TemperatureOverride {
    /// Wrap `inner`, replacing each request's temperature with `temperature`.
    pub fn new(inner: Arc<dyn LlmProvider>, temperature: f32) -> Self {
        Self { inner, temperature }
    }

    fn apply(&self, mut request: ChatRequest) -> ChatRequest {
        request.temperature = Some(self.temperature);
        request
    }
}

#[async_trait]
impl LlmProvider for TemperatureOverride {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn model(&self) -> &str {
        self.inner.model()
    }

    async fn complete(&self, request: ChatRequest) -> LlmResult<ChatResponse> {
        self.inner.complete(self.apply(request)).await
    }

    async fn complete_with_operation_id(
        &self,
        request: ChatRequest,
        operation_id: LlmOperationId,
    ) -> LlmResult<ChatResponse> {
        self.inner
            .complete_with_operation_id(self.apply(request), operation_id)
            .await
    }

    async fn complete_structured_raw(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
    ) -> LlmResult<serde_json::Value> {
        self.inner
            .complete_structured_raw(self.apply(request), schema)
            .await
    }

    async fn complete_structured_raw_with_operation_id(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
        operation_id: LlmOperationId,
    ) -> LlmResult<serde_json::Value> {
        self.inner
            .complete_structured_raw_with_operation_id(self.apply(request), schema, operation_id)
            .await
    }

    async fn complete_structured_with_usage(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
        operation_id: Option<LlmOperationId>,
    ) -> LlmResult<StructuredResponse> {
        self.inner
            .complete_structured_with_usage(self.apply(request), schema, operation_id)
            .await
    }

    fn candidate_health(&self) -> Vec<crate::health::CandidateHealth> {
        self.inner.candidate_health()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Records the temperature it was called with and answers with a stub.
    struct Recorder {
        seen: Mutex<Vec<Option<f32>>>,
    }

    #[async_trait]
    impl LlmProvider for Recorder {
        fn name(&self) -> &'static str {
            "recorder"
        }

        fn model(&self) -> &str {
            "recorder-model"
        }

        async fn complete(&self, request: ChatRequest) -> LlmResult<ChatResponse> {
            self.seen.lock().unwrap().push(request.temperature);
            Ok(ChatResponse {
                text: String::new(),
                usage: None,
                model: "recorder-model".into(),
            })
        }

        async fn complete_structured_raw(
            &self,
            request: ChatRequest,
            _schema: serde_json::Value,
        ) -> LlmResult<serde_json::Value> {
            self.seen.lock().unwrap().push(request.temperature);
            Ok(serde_json::json!({}))
        }
    }

    fn request(temperature: Option<f32>) -> ChatRequest {
        let mut request = ChatRequest::user_prompt("hi");
        request.temperature = temperature;
        request
    }

    #[tokio::test]
    async fn overrides_the_workload_temperature() {
        let inner = Arc::new(Recorder {
            seen: Mutex::new(Vec::new()),
        });
        let provider = TemperatureOverride::new(inner.clone(), 1.0);
        provider.complete(request(Some(0.2))).await.unwrap();
        assert_eq!(inner.seen.lock().unwrap().as_slice(), &[Some(1.0)]);
    }

    #[tokio::test]
    async fn overrides_structured_requests_too() {
        let inner = Arc::new(Recorder {
            seen: Mutex::new(Vec::new()),
        });
        let provider = TemperatureOverride::new(inner.clone(), 1.0);
        provider
            .complete_structured_raw(request(None), serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(inner.seen.lock().unwrap().as_slice(), &[Some(1.0)]);
    }
}
