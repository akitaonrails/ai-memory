//! Direct reranking through a generic `/rerank` HTTP endpoint.
//!
//! The request and response follow the shape Cohere's v2 rerank API
//! documents (<https://docs.cohere.com/reference/rerank>), which Jina
//! (<https://jina.ai/reranker/>), vLLM's `/rerank`, `/v1/rerank` and
//! `/v2/rerank` (<https://docs.vllm.ai/en/latest/models/pooling_models/scoring/>)
//! and OpenRouter's `/api/v1/rerank` also accept:
//! `{"model", "query", "documents": [string], "top_n"}` in,
//! `{"results": [{"index", "relevance_score"}]}` out. Voyage's own API
//! (`top_k`, `data`) and Text Embeddings Inference's native `/rerank`
//! (`texts`, `score`) use different field names and are not this shape.

use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use secrecy::{ExposeSecret as _, SecretString};
use serde::{Deserialize, Serialize};

use crate::auth::ProviderAuth;
use crate::decisions::{RerankRecording, direct_client, invalid, unit};
use crate::reranker::{
    QUERY_BUDGET_BYTES, RERANK_MAX_CANDIDATE_CHARS, RERANK_MAX_CANDIDATES, TITLE_BUDGET_BYTES,
    truncate_candidate_text, truncate_prompt_value,
};
use crate::scheduler::LlmSlotScheduler;
use crate::{
    LlmError, LlmResult, LlmWorkload, ProviderHealth, RerankCandidate, RerankScore, Reranker,
};

const MAX_REQUEST_BYTES: usize = 65_536;
const MAX_EXTENDED_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Validate an operator-configured rerank destination.
///
/// Accepts `https` to any host, or plain `http` only to a loopback IP literal
/// (a hostname such as `localhost` can resolve anywhere). Userinfo, a query
/// or a fragment are refused. Every accepted URL may carry a bearer
/// credential; the returned flag says whether the host is a loopback IP.
pub(crate) fn explicit_endpoint(raw: &str) -> LlmResult<(reqwest::Url, bool)> {
    let refused = || LlmError::NotConfigured("invalid rerank endpoint".into());
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| refused())?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(refused());
    }
    let loopback = url.host_str().is_some_and(|host| {
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
    });
    match url.scheme() {
        "https" if url.host_str().is_some_and(|host| !host.is_empty()) => Ok((url, loopback)),
        "http" if loopback => Ok((url, true)),
        _ => Err(refused()),
    }
}

/// Scores candidates with one request to an explicitly configured rerank API.
pub struct RerankApiReranker {
    client: reqwest::Client,
    api_key: Option<SecretString>,
    model: String,
    url: reqwest::Url,
    timeout: Duration,
    health: Option<ProviderHealth>,
    scheduler: Option<LlmSlotScheduler>,
    candidate_chars: Option<usize>,
}

impl RerankApiReranker {
    /// Construct the client from an explicit endpoint, model and credential.
    ///
    /// `auth` carries only the credential the operator named for this
    /// endpoint. A non-loopback endpoint requires one; a loopback endpoint
    /// (a local vLLM, say) may run without.
    ///
    /// # Errors
    /// Returns a configuration error for an invalid model or destination, or
    /// a missing credential for a non-loopback endpoint, without sending a request.
    pub fn new(auth: ProviderAuth, endpoint: &str, model: impl Into<String>) -> LlmResult<Self> {
        let model = model.into();
        if model.trim().is_empty() || model.len() > 128 {
            return Err(LlmError::NotConfigured("invalid rerank model".into()));
        }
        let (url, loopback) = explicit_endpoint(endpoint)?;
        let api_key = auth
            .optional_api_key()
            .filter(|key| !key.expose_secret().is_empty());
        if api_key.is_none() && !loopback {
            return Err(LlmError::NotConfigured(
                "a non-loopback rerank endpoint requires a credential".into(),
            ));
        }
        Ok(Self {
            client: direct_client()?,
            api_key,
            model,
            url,
            timeout: Duration::from_secs(crate::DEFAULT_REQUEST_TIMEOUT_SECS),
            health: None,
            scheduler: None,
            candidate_chars: None,
        })
    }

    /// Set the direct deadline; the stage retains its own outer deadline.
    #[must_use]
    pub fn with_timeout_secs(mut self, secs: u64) -> Self {
        self.timeout = Duration::from_secs(secs);
        self
    }

    /// Record direct calls in the native rerank workload accumulator.
    #[must_use]
    pub fn with_health(mut self, health: ProviderHealth) -> Self {
        self.health = Some(health);
        self
    }

    /// Share foreground slots with the server's other LLM workloads.
    #[must_use]
    pub fn with_scheduler(mut self, scheduler: LlmSlotScheduler) -> Self {
        self.scheduler = Some(scheduler);
        self
    }

    /// Override the per-candidate text budget in characters (`1..=RERANK_MAX_CANDIDATE_CHARS`).
    #[must_use]
    pub fn with_candidate_chars(mut self, candidate_chars: Option<usize>) -> Self {
        self.candidate_chars = candidate_chars.map(|n| n.clamp(1, RERANK_MAX_CANDIDATE_CHARS));
        self
    }

    fn request(&self, query: &str, candidates: &[RerankCandidate]) -> LlmResult<Vec<u8>> {
        if candidates.len() > RERANK_MAX_CANDIDATES {
            return Err(invalid("invalid rerank candidate pool"));
        }
        let request = Request {
            model: &self.model,
            query: truncate_prompt_value(query, QUERY_BUDGET_BYTES),
            documents: candidates
                .iter()
                .map(|candidate| {
                    let title = truncate_prompt_value(&candidate.title, TITLE_BUDGET_BYTES);
                    let text = truncate_candidate_text(&candidate.snippet, self.candidate_chars);
                    if title.is_empty() {
                        text
                    } else {
                        format!("{title}\n{text}")
                    }
                })
                .collect(),
            top_n: candidates.len(),
        };
        let bytes = serde_json::to_vec(&request)
            .map_err(|_| invalid("rerank request serialization failed"))?;
        let max_bytes = if self.candidate_chars.is_some() {
            MAX_EXTENDED_REQUEST_BYTES
        } else {
            MAX_REQUEST_BYTES
        };
        if bytes.len() > max_bytes {
            return Err(invalid("rerank request exceeds byte limit"));
        }
        Ok(bytes)
    }

    async fn execute(
        &self,
        bytes: Vec<u8>,
        candidates: &[RerankCandidate],
    ) -> LlmResult<Vec<RerankScore>> {
        let mut request = self.client.post(self.url.clone()).timeout(self.timeout);
        if let Some(api_key) = &self.api_key {
            request = request.bearer_auth(api_key.expose_secret());
        }
        let response = request
            .header("content-type", "application/json")
            .body(bytes)
            .send()
            .await
            .map_err(|_| invalid("rerank transport failed"))?;
        if !response.status().is_success() {
            return Err(LlmError::Provider {
                status: response.status().as_u16(),
                body: "rerank request failed".into(),
                retry_after: None,
            });
        }
        let bytes = crate::response::response_bytes_limited(response, MAX_RESPONSE_BYTES)
            .await
            .map_err(|_| invalid("rerank response read failed"))?;
        let response: Response =
            serde_json::from_slice(&bytes).map_err(|_| invalid("invalid rerank response"))?;
        scores(response.results, candidates)
    }
}

/// Map every `index` back onto its candidate. The documented
/// `relevance_score` is normalized to `[0, 1]`; anything outside that
/// range (raw logits from an activation-less model), a missing, duplicate
/// or out-of-range index is refused, so the stage keeps the fused order.
fn scores(results: Vec<ResultWire>, candidates: &[RerankCandidate]) -> LlmResult<Vec<RerankScore>> {
    if results.len() != candidates.len() {
        return Err(invalid("incomplete rerank results"));
    }
    let mut relevance = vec![None; candidates.len()];
    for result in results {
        let slot = relevance
            .get_mut(result.index)
            .ok_or_else(|| invalid("out-of-range rerank index"))?;
        if !unit(result.relevance_score) {
            return Err(invalid("rerank score outside [0, 1]"));
        }
        if slot.replace(result.relevance_score as f32).is_some() {
            return Err(invalid("duplicate rerank index"));
        }
    }
    candidates
        .iter()
        .zip(relevance)
        .map(|(candidate, relevance)| {
            Ok(RerankScore {
                id: candidate.id.clone(),
                relevance: relevance.ok_or_else(|| invalid("incomplete rerank results"))?,
            })
        })
        .collect()
}

#[async_trait]
impl Reranker for RerankApiReranker {
    fn name(&self) -> &'static str {
        "rerank-api"
    }
    fn model(&self) -> &str {
        &self.model
    }

    async fn rerank(
        &self,
        query: &str,
        candidates: &[RerankCandidate],
    ) -> LlmResult<Vec<RerankScore>> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let _permit = match &self.scheduler {
            Some(scheduler) => Some(scheduler.acquire(LlmWorkload::Rerank, None).await),
            None => None,
        };
        let mut recording = RerankRecording::start(self.health.as_ref());
        let result = async {
            let bytes = self.request(query, candidates)?;
            recording.estimate_input(&bytes);
            self.execute(bytes, candidates).await
        }
        .await;
        recording.finish(&result);
        result
    }
}

#[derive(Serialize)]
struct Request<'a> {
    model: &'a str,
    query: String,
    documents: Vec<String>,
    top_n: usize,
}
#[derive(Deserialize)]
struct Response {
    results: Vec<ResultWire>,
}
#[derive(Deserialize)]
struct ResultWire {
    index: usize,
    relevance_score: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_endpoint_accepts_https_and_loopback_http_only() {
        for (raw, loopback) in [
            ("https://api.cohere.com/v2/rerank", false),
            ("https://openrouter.ai/api/v1/rerank", false),
            ("https://gateway.example:8443/custom/path", false),
            ("https://127.0.0.1:8443/rerank", true),
            ("http://127.0.0.1:8000/v1/rerank", true),
            ("http://[::1]:8000/rerank", true),
        ] {
            let (url, is_loopback) = explicit_endpoint(raw).unwrap();
            assert_eq!(is_loopback, loopback, "{raw}");
            assert_eq!(url.as_str(), raw, "{raw}: the configured path is kept");
        }
        for raw in [
            "http://api.cohere.com/v2/rerank",
            "http://localhost:8000/rerank",
            "http://192.0.2.1:8000/rerank",
            "https://user:pass@api.cohere.com/v2/rerank",
            "https://token@api.cohere.com/v2/rerank",
            "https://api.cohere.com/v2/rerank?key=x",
            "https://api.cohere.com/v2/rerank#frag",
            "ftp://127.0.0.1/rerank",
            "file:///etc/passwd",
            "not a url",
            "",
        ] {
            assert!(explicit_endpoint(raw).is_err(), "{raw}");
        }
    }

    fn auth(key: Option<&str>) -> ProviderAuth {
        ProviderAuth::optional_api_key_from_env(
            "rerank_endpoint.api_key_env",
            key.map(|key| SecretString::from(key.to_owned())),
        )
    }

    #[test]
    fn remote_endpoint_requires_a_credential_and_loopback_may_omit_it() {
        let err = RerankApiReranker::new(auth(None), "https://api.cohere.com/v2/rerank", "m")
            .err()
            .unwrap();
        assert!(err.to_string().contains("requires a credential"), "{err}");
        assert!(RerankApiReranker::new(auth(Some("")), "https://x.example/r", "m").is_err());
        assert!(RerankApiReranker::new(auth(None), "http://127.0.0.1:1/rerank", "m").is_ok());
        assert!(RerankApiReranker::new(auth(Some("k")), "https://x.example/r", "m").is_ok());
        for model in ["", "  ", &"m".repeat(129)] {
            assert!(RerankApiReranker::new(auth(Some("k")), "https://x.example/r", model).is_err());
        }
    }

    fn pool() -> Vec<RerankCandidate> {
        ["a", "b", "c"]
            .into_iter()
            .map(|id| RerankCandidate {
                id: id.into(),
                title: id.into(),
                snippet: id.into(),
            })
            .collect()
    }

    fn wire(pairs: &[(usize, f64)]) -> Vec<ResultWire> {
        pairs
            .iter()
            .map(|&(index, relevance_score)| ResultWire {
                index,
                relevance_score,
            })
            .collect()
    }

    #[test]
    fn scores_map_indexes_and_refuse_malformed_results() {
        let scores = scores(wire(&[(2, 0.9), (0, 0.1), (1, 0.0)]), &pool()).unwrap();
        let mapped: Vec<_> = scores
            .iter()
            .map(|score| (score.id.as_str(), score.relevance))
            .collect();
        assert_eq!(mapped, [("a", 0.1), ("b", 0.0), ("c", 0.9)]);
        for bad in [
            wire(&[(0, 0.1), (1, 0.2)]),
            wire(&[(0, 0.1), (1, 0.2), (3, 0.3)]),
            wire(&[(0, 0.1), (1, 0.2), (1, 0.3)]),
            wire(&[(0, 0.1), (1, 0.2), (2, 1.5)]),
            wire(&[(0, 0.1), (1, 0.2), (2, -0.1)]),
            wire(&[(0, 0.1), (1, 0.2), (2, f64::NAN)]),
            wire(&[(0, 0.1), (1, 0.2), (2, 0.3), (0, 0.4)]),
        ] {
            assert!(super::scores(bad, &pool()).is_err());
        }
    }

    #[test]
    fn candidate_chars_allows_longer_documents_within_extended_limit() {
        let auth = ProviderAuth::optional_api_key_from_env("RERANK_TEST_KEY", None);
        let adapter = RerankApiReranker::new(auth, "http://127.0.0.1:9/rerank", "rerank-model")
            .unwrap()
            .with_candidate_chars(Some(2_000));
        let candidates = vec![RerankCandidate {
            id: "a".into(),
            title: "Title".into(),
            snippet: "й".repeat(2_500),
        }];
        let bytes = adapter.request("query", &candidates).unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let doc = payload["documents"][0].as_str().unwrap();
        assert!(doc.contains("Title\n"));
        assert!(doc.len() > 4_000);
    }
}
