//! Fallback API keys for one embedding provider.
//!
//! `[[llm_fallbacks]]` covers generation only; the embedder runs with one
//! credential, so when that key runs out of credit every new page is indexed
//! without a vector until an operator notices. [`EmbeddingKeyFallback`] holds
//! one embedder per configured key, all built from the same provider, model,
//! dimension, base URL and prefixes, so every vector keeps the stored
//! `(provider, model, dim)` identity and no re-embedding is ever needed. It
//! moves to the next key only when the failure is about the key: exhausted
//! credit or quota (`LlmError::is_quota_exhausted`, any status) or a rate
//! limit. Any other failure returns at once: another key of the same provider
//! cannot fix a bad request or an outage, and, as in the LLM chain, a plain
//! `401` is a key the operator has to fix, which failing over would hide.
//!
//! A key set aside stays out for its cooldown, then the next call probes it
//! again, so a topped-up primary takes back over without a restart. When
//! every key is cooling down, the call probes the primary rather than failing
//! without asking the provider. Cooldowns live in memory only, like the LLM
//! chain's circuits in [`crate::fallback`].

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tracing::{info, warn};

use crate::embedding::Embedder;
use crate::error::{LlmError, LlmResult};
use crate::fallback::CIRCUIT_COOLDOWN;

/// The longest a rate-limit hint may keep a key out.
const MAX_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60 * 60);

/// How long a key that reported exhausted credit or quota stays out.
///
/// Same rule as the LLM chain's quota circuit: a reset hint stretches the
/// cooldown, never shortens it, so a key whose provider says "back in two
/// hours" is not re-probed every `quota_cooldown` until then. Shared with the
/// `gemini-decisions` key rotation.
pub(crate) fn quota_key_hold(retry_after: Option<Duration>, quota_cooldown: Duration) -> Duration {
    retry_after
        .unwrap_or(quota_cooldown)
        .max(quota_cooldown)
        .min(MAX_RATE_LIMIT_COOLDOWN.max(quota_cooldown))
}

/// How long a rate-limited key stays out: the provider's retry hint, kept
/// between [`CIRCUIT_COOLDOWN`] and one hour.
pub(crate) fn rate_limit_key_hold(retry_after: Option<Duration>) -> Duration {
    retry_after
        .unwrap_or(CIRCUIT_COOLDOWN)
        .clamp(CIRCUIT_COOLDOWN, MAX_RATE_LIMIT_COOLDOWN)
}

/// Hold a key out until `now + cooldown`, returning the hold in force. An
/// overlapping failure can extend the hold, but must not end it early.
pub(crate) fn extend_key_hold(
    cooling_until: &Mutex<Option<Instant>>,
    now: Instant,
    cooldown: Duration,
) -> Instant {
    let deadline = now + cooldown;
    let mut current = cooling_until.lock().unwrap_or_else(|e| e.into_inner());
    let until = current.map_or(deadline, |current| current.max(deadline));
    *current = Some(until);
    until
}

/// Whether a key set aside by [`extend_key_hold`] is still cooling down.
pub(crate) fn key_is_cooling(cooling_until: &Mutex<Option<Instant>>, now: Instant) -> bool {
    cooling_until
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|until| until > now)
}

struct EmbeddingKeyEntry {
    embedder: Arc<dyn Embedder>,
    cooling_until: Mutex<Option<Instant>>,
}

/// One embedding provider behind several API keys, tried in order.
///
/// Built by `factory::build_embedder` when `embedding_fallback_api_key_envs`
/// names at least one key. Identity methods answer from the primary; every
/// key's embedder shares them by construction.
pub struct EmbeddingKeyFallback {
    entries: Vec<EmbeddingKeyEntry>,
    quota_cooldown: Duration,
    last_answering: Mutex<usize>,
}

/// Which embedding entry point a call uses; Google sends a different task
/// type for each, so the fallback must forward the same one.
#[derive(Clone, Copy)]
enum EmbeddingCall {
    Plain,
    Document,
    Query,
}

impl EmbeddingKeyFallback {
    /// Wrap one embedder per key, primary first.
    ///
    /// `quota_cooldown` is how long a key that reported exhausted credit or
    /// quota is skipped, stretched to the provider's reset hint when that is
    /// longer; a rate-limited key is skipped for the provider's retry hint or
    /// [`CIRCUIT_COOLDOWN`].
    ///
    /// ```ignore
    /// let fallback = EmbeddingKeyFallback::new(vec![primary, reserve], DEFAULT_QUOTA_COOLDOWN)?;
    /// ```
    ///
    /// # Errors
    /// [`LlmError::NotConfigured`] when `embedders` is empty: every identity
    /// method answers from the primary, so a keyless chain has nothing to
    /// answer with.
    pub fn new(embedders: Vec<Arc<dyn Embedder>>, quota_cooldown: Duration) -> LlmResult<Self> {
        if embedders.is_empty() {
            return Err(LlmError::NotConfigured(
                "embedding key fallback needs at least the primary key".into(),
            ));
        }
        let entries = embedders
            .into_iter()
            .map(|embedder| EmbeddingKeyEntry {
                embedder,
                cooling_until: Mutex::new(None),
            })
            .collect();
        Ok(Self {
            entries,
            quota_cooldown,
            last_answering: Mutex::new(0),
        })
    }

    fn primary(&self) -> &Arc<dyn Embedder> {
        &self.entries[0].embedder
    }

    /// Keys whose cooldown has ended, in order; the primary alone when every
    /// key is still cooling down.
    fn eligible_positions(&self) -> Vec<usize> {
        let now = Instant::now();
        let eligible: Vec<usize> = (0..self.entries.len())
            .filter(|&position| !key_is_cooling(&self.entries[position].cooling_until, now))
            .collect();
        if eligible.is_empty() {
            vec![0]
        } else {
            eligible
        }
    }

    /// The cooldown a failure earns, or `None` when another key cannot help.
    fn cooldown_for(&self, err: &LlmError) -> Option<Duration> {
        if err.is_quota_exhausted() {
            return Some(quota_key_hold(err.retry_after(), self.quota_cooldown));
        }
        if err.http_status() == Some(429) {
            return Some(rate_limit_key_hold(err.retry_after()));
        }
        None
    }

    fn set_aside(&self, position: usize, cooldown: Duration, err: &LlmError) {
        let now = Instant::now();
        let until = extend_key_hold(&self.entries[position].cooling_until, now, cooldown);
        // Redacted fields only: a provider error's `Display` carries the
        // upstream body. The key itself is never logged, only its position.
        warn!(
            provider = self.primary().provider(),
            key_position = position,
            error_class = err.class(),
            error_status = ?err.http_status(),
            cooldown_secs = until.saturating_duration_since(now).as_secs(),
            "embedding API key set aside; trying the next configured key"
        );
    }

    fn record_answer(&self, position: usize) {
        *self.entries[position]
            .cooling_until
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let previous = std::mem::replace(
            &mut *self
                .last_answering
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            position,
        );
        if previous != position {
            info!(
                provider = self.primary().provider(),
                key_position = position,
                "embeddings now answered with this configured API key"
            );
        }
    }

    async fn embed_with_fallback(&self, call: EmbeddingCall, text: &str) -> LlmResult<Vec<f32>> {
        let mut last_error = None;
        for position in self.eligible_positions() {
            let embedder = &self.entries[position].embedder;
            let outcome = match call {
                EmbeddingCall::Plain => embedder.embed(text).await,
                EmbeddingCall::Document => embedder.embed_document(text).await,
                EmbeddingCall::Query => embedder.embed_query(text).await,
            };
            let err = match outcome {
                Ok(vector) => {
                    self.record_answer(position);
                    return Ok(vector);
                }
                Err(err) => err,
            };
            let Some(cooldown) = self.cooldown_for(&err) else {
                return Err(err);
            };
            self.set_aside(position, cooldown, &err);
            last_error = Some(err);
        }
        Err(last_error.unwrap_or_else(|| {
            LlmError::NotConfigured("embedding key fallback has no keys".into())
        }))
    }
}

#[async_trait]
impl Embedder for EmbeddingKeyFallback {
    fn provider(&self) -> &'static str {
        self.primary().provider()
    }

    fn model(&self) -> &str {
        self.primary().model()
    }

    fn model_identity(&self) -> String {
        self.primary().model_identity()
    }

    fn dim(&self) -> u32 {
        self.primary().dim()
    }

    async fn embed(&self, text: &str) -> LlmResult<Vec<f32>> {
        self.embed_with_fallback(EmbeddingCall::Plain, text).await
    }

    async fn embed_document(&self, text: &str) -> LlmResult<Vec<f32>> {
        self.embed_with_fallback(EmbeddingCall::Document, text)
            .await
    }

    async fn embed_query(&self, text: &str) -> LlmResult<Vec<f32>> {
        self.embed_with_fallback(EmbeddingCall::Query, text).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Answers every call with one scripted outcome and counts the calls.
    struct ScriptedKeyEmbedder {
        status: Option<u16>,
        body: &'static str,
        retry_after: Option<Duration>,
        calls: AtomicUsize,
        last_call: Mutex<Option<&'static str>>,
    }

    impl ScriptedKeyEmbedder {
        fn answering() -> Arc<Self> {
            Self::failing_with(None, "")
        }

        fn failing_with(status: Option<u16>, body: &'static str) -> Arc<Self> {
            Arc::new(Self {
                status,
                body,
                retry_after: None,
                calls: AtomicUsize::new(0),
                last_call: Mutex::new(None),
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn outcome(&self, entry: &'static str) -> LlmResult<Vec<f32>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_call.lock().unwrap() = Some(entry);
            match self.status {
                None => Ok(vec![1.0, 0.0]),
                Some(status) => Err(LlmError::Provider {
                    status,
                    body: self.body.into(),
                    retry_after: self.retry_after,
                }),
            }
        }
    }

    #[async_trait]
    impl Embedder for ScriptedKeyEmbedder {
        fn provider(&self) -> &'static str {
            "google"
        }
        fn model(&self) -> &str {
            "gemini-embedding-2-preview"
        }
        fn dim(&self) -> u32 {
            2
        }
        async fn embed(&self, _text: &str) -> LlmResult<Vec<f32>> {
            self.outcome("plain")
        }
        async fn embed_document(&self, _text: &str) -> LlmResult<Vec<f32>> {
            self.outcome("document")
        }
        async fn embed_query(&self, _text: &str) -> LlmResult<Vec<f32>> {
            self.outcome("query")
        }
    }

    const DEPLETED: &str = r#"{"error":{"code":402,"message":"Your prepayment credits are depleted.","status":"RESOURCE_EXHAUSTED"}}"#;

    fn fallback(keys: &[&Arc<ScriptedKeyEmbedder>]) -> EmbeddingKeyFallback {
        let embedders = keys
            .iter()
            .map(|key| Arc::clone(*key) as Arc<dyn Embedder>)
            .collect();
        EmbeddingKeyFallback::new(embedders, Duration::from_secs(900)).unwrap()
    }

    fn quota_error(retry_after: Option<Duration>) -> LlmError {
        LlmError::Provider {
            status: 402,
            body: DEPLETED.into(),
            retry_after,
        }
    }

    #[test]
    fn an_empty_key_list_is_refused_instead_of_panicking_later() {
        let result = EmbeddingKeyFallback::new(Vec::new(), Duration::from_secs(900));
        assert!(matches!(result, Err(LlmError::NotConfigured(_))));
    }

    #[test]
    fn a_quota_reset_hint_stretches_the_cooldown_but_never_shortens_it() {
        let chain = fallback(&[
            &ScriptedKeyEmbedder::answering(),
            &ScriptedKeyEmbedder::answering(),
        ]);
        let secs = |hint: Option<u64>| {
            chain
                .cooldown_for(&quota_error(hint.map(Duration::from_secs)))
                .map(|cooldown| cooldown.as_secs())
        };
        assert_eq!(secs(None), Some(900));
        assert_eq!(secs(Some(60)), Some(900), "a short hint never shortens it");
        assert_eq!(secs(Some(2 * 60 * 60)), Some(60 * 60), "capped at one hour");
        assert_eq!(secs(Some(1_800)), Some(1_800), "a longer hint stretches it");
    }

    #[tokio::test]
    async fn a_key_out_of_quota_until_its_reset_hint_is_not_probed_before_it() {
        let primary = Arc::new(ScriptedKeyEmbedder {
            status: Some(402),
            body: DEPLETED,
            retry_after: Some(Duration::from_secs(1_800)),
            calls: AtomicUsize::new(0),
            last_call: Mutex::new(None),
        });
        let reserve = ScriptedKeyEmbedder::answering();
        let chain = fallback(&[&primary, &reserve]);

        chain.embed("one").await.unwrap();
        let until = chain.entries[0]
            .cooling_until
            .lock()
            .unwrap()
            .expect("the primary is set aside");
        let remaining = until.saturating_duration_since(Instant::now());
        assert!(
            remaining > Duration::from_secs(900),
            "cooldown {remaining:?} ignored the 1800s reset hint"
        );
    }

    #[tokio::test]
    async fn exhausted_credit_on_the_primary_is_answered_by_the_next_key() {
        let primary = ScriptedKeyEmbedder::failing_with(Some(402), DEPLETED);
        let reserve = ScriptedKeyEmbedder::answering();
        let chain = fallback(&[&primary, &reserve]);

        assert_eq!(chain.embed_document("page").await.unwrap(), vec![1.0, 0.0]);
        assert_eq!(*reserve.last_call.lock().unwrap(), Some("document"));
    }

    #[tokio::test]
    async fn a_key_set_aside_is_not_called_again_during_its_cooldown() {
        let primary = ScriptedKeyEmbedder::failing_with(Some(402), DEPLETED);
        let reserve = ScriptedKeyEmbedder::answering();
        let chain = fallback(&[&primary, &reserve]);

        chain.embed_query("one").await.unwrap();
        chain.embed_query("two").await.unwrap();

        assert_eq!((primary.calls(), reserve.calls()), (1, 2));
    }

    #[tokio::test]
    async fn a_rate_limited_key_moves_to_the_next_key() {
        let primary = ScriptedKeyEmbedder::failing_with(Some(429), "{}");
        let reserve = ScriptedKeyEmbedder::answering();
        let chain = fallback(&[&primary, &reserve]);

        assert!(chain.embed("text").await.is_ok());
        assert_eq!(reserve.calls(), 1);
    }

    #[tokio::test]
    async fn overlapping_rate_limits_keep_the_later_cooldown() {
        #[derive(Default)]
        struct ConcurrentPrimary {
            first_started: tokio::sync::Notify,
            finish_first: tokio::sync::Notify,
        }

        #[async_trait]
        impl Embedder for ConcurrentPrimary {
            fn provider(&self) -> &'static str {
                "google"
            }
            fn model(&self) -> &str {
                "gemini-embedding-2-preview"
            }
            fn dim(&self) -> u32 {
                2
            }
            async fn embed(&self, text: &str) -> LlmResult<Vec<f32>> {
                let retry_after = if text == "first" {
                    self.first_started.notify_one();
                    self.finish_first.notified().await;
                    None
                } else {
                    Some(Duration::from_secs(1_800))
                };
                Err(LlmError::Provider {
                    status: 429,
                    body: "{}".into(),
                    retry_after,
                })
            }
        }

        let primary = Arc::new(ConcurrentPrimary::default());
        let reserve = ScriptedKeyEmbedder::answering();
        let chain = EmbeddingKeyFallback::new(
            vec![primary.clone(), reserve.clone()],
            Duration::from_secs(900),
        )
        .unwrap();
        let deadline = || chain.entries[0].cooling_until.lock().unwrap().unwrap();
        let (first, long_deadline) = tokio::join!(chain.embed("first"), async {
            primary.first_started.notified().await;
            chain.embed("second").await.unwrap();
            let long_deadline = deadline();
            primary.finish_first.notify_one();
            long_deadline
        });
        first.unwrap();

        assert_eq!(reserve.calls(), 2);
        assert_eq!(
            deadline(),
            long_deadline,
            "the short hold replaced the long one"
        );
    }

    #[tokio::test]
    async fn a_bad_request_invalid_key_or_outage_returns_without_trying_other_keys() {
        for status in [400, 401, 403, 500, 503] {
            let primary = ScriptedKeyEmbedder::failing_with(Some(status), "{}");
            let reserve = ScriptedKeyEmbedder::answering();
            let chain = fallback(&[&primary, &reserve]);

            let err = chain.embed("text").await.unwrap_err();
            assert_eq!(err.http_status(), Some(status));
            assert_eq!(reserve.calls(), 0, "status {status}");
        }
    }

    #[tokio::test]
    async fn every_key_cooling_down_probes_the_primary_and_returns_its_error() {
        let primary = ScriptedKeyEmbedder::failing_with(Some(402), DEPLETED);
        let reserve = ScriptedKeyEmbedder::failing_with(Some(402), DEPLETED);
        let chain = fallback(&[&primary, &reserve]);

        assert_eq!(
            chain.embed("one").await.unwrap_err().http_status(),
            Some(402)
        );
        assert_eq!(
            chain.embed("two").await.unwrap_err().http_status(),
            Some(402)
        );

        assert_eq!((primary.calls(), reserve.calls()), (2, 1));
    }

    #[test]
    fn identity_comes_from_the_primary_so_stored_vectors_stay_valid() {
        let chain = fallback(&[
            &ScriptedKeyEmbedder::answering(),
            &ScriptedKeyEmbedder::answering(),
        ]);
        assert_eq!(
            (chain.provider(), chain.model_identity(), chain.dim()),
            ("google", "gemini-embedding-2-preview".to_string(), 2)
        );
    }
}
