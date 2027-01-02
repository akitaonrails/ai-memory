//! Fallback API keys for the `gemini-decisions` reranker.
//!
//! Every search starts with the primary key. When it fails in a way another
//! key can answer, the same search moves to the next configured key; any
//! other failure returns at once. The rules are
//! [`EmbeddingKeyFallback`](crate::EmbeddingKeyFallback)'s, through the
//! shared [`fallback_key_cooldown`].
//!
//! The keys live inside
//! [`GeminiDecisionsReranker`](crate::GeminiDecisionsReranker) instead of a
//! wrapper like `EmbeddingKeyFallback`: a wrapper around one reranker per key
//! would take one foreground slot and record one rerank call per key, rebuild
//! the request for each, and could not classify a failure before the adapter
//! drops the upstream body.
//!
//! A search always sends at least one request: it tries the keys that are not
//! set aside, in configured order, or else the primary alone. Set-aside state
//! lives in memory only, like `EmbeddingKeyFallback`'s.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use secrecy::{ExposeSecret as _, SecretString};
use tracing::{info, warn};

use crate::decisions::invalid;
use crate::embedding_key_fallback::fallback_key_cooldown;
use crate::error::{LlmError, LlmResult};
use crate::fallback::DEFAULT_QUOTA_COOLDOWN;

struct GeminiDecisionsKeyEntry {
    api_key: Option<SecretString>,
    cooling_until: Mutex<Option<Instant>>,
}

/// The `gemini-decisions` credentials, primary first. A keyless loopback
/// gateway holds one entry without a key.
pub(crate) struct GeminiDecisionsKeys {
    entries: Vec<GeminiDecisionsKeyEntry>,
    quota_cooldown: Duration,
    last_answering: Mutex<usize>,
}

impl GeminiDecisionsKeys {
    /// The primary credential alone; `None` on a keyless loopback gateway.
    pub(crate) fn primary(api_key: Option<SecretString>) -> Self {
        Self {
            entries: vec![GeminiDecisionsKeyEntry {
                api_key,
                cooling_until: Mutex::new(None),
            }],
            quota_cooldown: DEFAULT_QUOTA_COOLDOWN,
            last_answering: Mutex::new(0),
        }
    }

    /// Append fallback keys after the primary, tried in this order.
    /// `quota_cooldown` is the window `EmbeddingKeyFallback::new` takes. An
    /// empty list changes nothing.
    ///
    /// # Errors
    /// [`LlmError::NotConfigured`] when the primary has no key, since a
    /// keyless gateway would otherwise start receiving keys, and a
    /// configuration error for a blank key.
    pub(crate) fn with_fallbacks(
        mut self,
        keys: Vec<SecretString>,
        quota_cooldown: Duration,
    ) -> LlmResult<Self> {
        if keys.is_empty() {
            return Ok(self);
        }
        if self.entries.iter().any(|entry| entry.api_key.is_none()) {
            return Err(LlmError::NotConfigured(
                "Gemini Decisions fallback API keys need a primary credential \
                 (rerank_endpoint.api_key_env on a gateway)"
                    .into(),
            ));
        }
        if keys.iter().any(|key| key.expose_secret().trim().is_empty()) {
            return Err(invalid("invalid Gemini Decisions configuration"));
        }
        self.entries
            .extend(keys.into_iter().map(|key| GeminiDecisionsKeyEntry {
                api_key: Some(key),
                cooling_until: Mutex::new(None),
            }));
        self.quota_cooldown = quota_cooldown;
        Ok(self)
    }

    /// Keys not set aside, in configured order; otherwise the primary alone,
    /// so a search always sends a request.
    pub(crate) fn positions_to_try(&self) -> Vec<usize> {
        let now = Instant::now();
        let eligible: Vec<usize> = (0..self.entries.len())
            .filter(|&position| {
                let until = self.entries[position]
                    .cooling_until
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                until.is_none_or(|until| until <= now)
            })
            .collect();
        if eligible.is_empty() {
            vec![0]
        } else {
            eligible
        }
    }

    /// The key at `position`; `None` on a keyless loopback gateway.
    pub(crate) fn api_key(&self, position: usize) -> Option<&SecretString> {
        self.entries
            .get(position)
            .and_then(|entry| entry.api_key.as_ref())
    }

    /// The cooldown a failure earns, or `None` when another key cannot answer
    /// it. A single key never earns one: no next key could take the search,
    /// so a reranker without fallback keys sends each search as it did
    /// before, with no set-aside and no log line.
    pub(crate) fn cooldown_for(&self, err: &LlmError) -> Option<Duration> {
        if self.entries.len() < 2 {
            return None;
        }
        fallback_key_cooldown(err, self.quota_cooldown)
    }

    pub(crate) fn set_aside(&self, position: usize, cooldown: Duration, err: &LlmError) {
        let now = Instant::now();
        let deadline = now + cooldown;
        let until = {
            let mut current = self.entries[position]
                .cooling_until
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // An overlapping failure can extend the hold, but must not end it early.
            let until = current.map_or(deadline, |current| current.max(deadline));
            *current = Some(until);
            until
        };
        // Redacted fields only: the scrubbed error's `Display` still carries
        // the upstream body. The key itself is never logged, only its position.
        warn!(
            reranker = "gemini-decisions",
            key_position = position,
            error_class = err.class(),
            error_status = ?err.http_status(),
            cooldown_secs = until.saturating_duration_since(now).as_secs(),
            "Gemini Decisions API key set aside; trying the next configured key"
        );
    }

    pub(crate) fn record_answer(&self, position: usize) {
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
                reranker = "gemini-decisions",
                key_position = position,
                "Gemini Decisions searches now answered with this configured API key"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Differs from the default window, so a test can tell the configured
    /// one was kept.
    const FALLBACK_KEY_COOLDOWN: Duration = Duration::from_secs(600);

    /// Built at run time, so no key-shaped literal trips gitleaks'
    /// `generic-api-key` rule and `.gitleaks.toml` needs no new exemption.
    fn key(position: usize) -> SecretString {
        SecretString::from(format!("SYNTHETIC_FALLBACK_KEY_{position}"))
    }

    fn keys(count: usize) -> GeminiDecisionsKeys {
        GeminiDecisionsKeys::primary(Some(key(0)))
            .with_fallbacks((1..count).map(key).collect(), FALLBACK_KEY_COOLDOWN)
            .unwrap()
    }

    fn failure(status: u16, retry_after: Option<Duration>) -> LlmError {
        LlmError::Provider {
            status,
            body: "{}".into(),
            retry_after,
        }
    }

    fn cooling_until(keys: &GeminiDecisionsKeys, position: usize) -> Option<Instant> {
        *keys.entries[position].cooling_until.lock().unwrap()
    }

    #[test]
    fn fallback_keys_need_a_primary_credential_and_refuse_a_blank_key() {
        let keyless =
            GeminiDecisionsKeys::primary(None).with_fallbacks(vec![key(1)], FALLBACK_KEY_COOLDOWN);
        assert!(matches!(keyless, Err(LlmError::NotConfigured(_))));

        let unchanged = GeminiDecisionsKeys::primary(None)
            .with_fallbacks(Vec::new(), FALLBACK_KEY_COOLDOWN)
            .unwrap();
        assert!(
            unchanged.api_key(0).is_none() && unchanged.entries.len() == 1,
            "an empty list leaves a keyless loopback gateway as it was"
        );

        let blank = GeminiDecisionsKeys::primary(Some(key(0))).with_fallbacks(
            vec![key(1), SecretString::from("  ")],
            FALLBACK_KEY_COOLDOWN,
        );
        assert!(matches!(
            blank,
            Err(LlmError::UnexpectedShape(message))
                if message == "invalid Gemini Decisions configuration"
        ));
    }

    #[test]
    fn a_single_key_is_never_set_aside() {
        let single = GeminiDecisionsKeys::primary(Some(key(0)));
        let still_single = GeminiDecisionsKeys::primary(Some(key(0)))
            .with_fallbacks(Vec::new(), FALLBACK_KEY_COOLDOWN)
            .unwrap();
        for keys in [&single, &still_single] {
            for err in [
                failure(429, Some(Duration::from_secs(60))),
                failure(402, None),
            ] {
                assert_eq!(keys.cooldown_for(&err), None, "{err:?}");
            }
            assert_eq!(keys.positions_to_try(), [0]);
        }
    }

    #[test]
    fn keys_are_tried_in_order_skipping_the_ones_set_aside() {
        let keys = keys(3);
        assert_eq!(keys.positions_to_try(), [0, 1, 2]);
        assert_eq!(
            keys.api_key(2)
                .map(|secret| secret.expose_secret().to_owned()),
            Some(key(2).expose_secret().to_owned())
        );

        let err = failure(429, None);
        keys.set_aside(1, Duration::from_secs(60), &err);
        assert_eq!(keys.positions_to_try(), [0, 2]);
        keys.set_aside(0, Duration::from_secs(60), &err);
        assert_eq!(keys.positions_to_try(), [2]);
    }

    #[test]
    fn positions_to_try_is_never_empty() {
        let keys = keys(2);
        let err = failure(402, None);
        keys.set_aside(0, Duration::from_secs(60), &err);
        keys.set_aside(1, Duration::from_secs(60), &err);
        assert_eq!(keys.positions_to_try(), [0], "the primary is asked");
        assert_eq!(GeminiDecisionsKeys::primary(None).positions_to_try(), [0]);
    }

    #[test]
    fn a_set_aside_key_comes_back_first_once_its_cooldown_ends() {
        let keys = keys(2);
        keys.set_aside(0, Duration::from_secs(60), &failure(429, None));
        keys.record_answer(1);
        assert_eq!(keys.positions_to_try(), [1]);

        // The cooldown ends: the primary leads again, ahead of the key that
        // answered last.
        *keys.entries[0].cooling_until.lock().unwrap() = Some(Instant::now());
        assert_eq!(keys.positions_to_try(), [0, 1]);
    }

    #[test]
    fn overlapping_failures_keep_the_later_cooldown() {
        let keys = keys(2);
        let err = failure(429, None);
        keys.set_aside(0, Duration::from_secs(1_800), &err);
        let long = cooling_until(&keys, 0);
        keys.set_aside(0, Duration::from_secs(30), &err);
        assert!(long.is_some());
        assert_eq!(
            cooling_until(&keys, 0),
            long,
            "the short hold replaced the long one"
        );
    }

    #[test]
    fn only_failures_another_key_can_answer_move_the_search_on() {
        let keys = keys(2);
        let secs = |err: LlmError| keys.cooldown_for(&err).map(|cooldown| cooldown.as_secs());
        let code_402 = LlmError::Provider {
            status: 402,
            body: r#"{"error":{"code":402}}"#.into(),
            retry_after: None,
        };
        assert_eq!(secs(code_402), Some(FALLBACK_KEY_COOLDOWN.as_secs()));
        assert_eq!(secs(failure(429, None)), Some(30));
        assert_eq!(
            secs(failure(429, Some(Duration::from_secs(120)))),
            Some(120)
        );
        for status in [400, 401, 403, 500, 503] {
            assert_eq!(secs(failure(status, None)), None, "status {status}");
        }
        assert_eq!(secs(invalid("Gemini Decisions transport failed")), None);
    }
}
