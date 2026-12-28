//! Round-robin with failover over the API keys of the `gemini-decisions`
//! reranker.
//!
//! The reranker has no provider chain: with one key, a key that is
//! rate-limited, out of quota, revoked or failing costs every search it
//! answers its rerank. Extra keys take over those searches.
//!
//! Search *n* starts at live key *n* (modulo the live keys) and tries the
//! others in order. A key whose failure another key can fix ([`KeyFailure`])
//! is set aside for a cooldown and the same search moves on; any other
//! failure ends the search, because another key cannot fix a malformed
//! request. A key cooling down is skipped; when every key is, the search
//! sends nothing and keeps its fused order. A single key is never set aside,
//! so a single-key install sends every search exactly as before. Cooldowns
//! live in memory only, like [`crate::embedding_key_fallback`]'s.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use secrecy::{ExposeSecret as _, SecretString};
use tracing::warn;

use crate::embedding_key_fallback::{
    extend_key_hold, key_is_cooling, quota_key_hold, rate_limit_key_hold,
};
use crate::error::{LlmError, LlmResult};
use crate::fallback::DEFAULT_QUOTA_COOLDOWN;

/// Markers of a `400` that refuses the key or its project rather than the
/// request: an invalid or expired key (the error reference lists `401` for
/// it, the troubleshooting guide says `400` also covers invalid keys), or
/// `FAILED_PRECONDITION`, an unmet project prerequisite such as disabled
/// billing. <https://aistudio.google.com/docs/api-errors>,
/// <https://aistudio.google.com/docs/troubleshooting>.
const REJECTED_KEY_MARKERS: [&str; 4] = [
    "api_key_invalid",
    "api key not valid",
    "api key expired",
    "failed_precondition",
];

/// Why one key's attempt failed in a way the next key can fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyFailure {
    /// Exhausted credit or quota (a daily limit, depleted prepaid credit).
    QuotaExhausted,
    /// A per-minute request or token limit (`429`).
    RateLimited,
    /// The key or its project was refused: `401`, `403`, or a `400` that
    /// names the key or an unmet project prerequisite.
    Rejected,
    /// A `5xx` or a transport failure on this attempt.
    Unavailable,
}

impl KeyFailure {
    /// Classify a failed response from its bounded, scrubbed provider error.
    /// `None` means another key cannot help (a malformed request, a redirect).
    pub(crate) fn classify(err: &LlmError) -> Option<Self> {
        if err.is_quota_exhausted() {
            return Some(Self::QuotaExhausted);
        }
        match err.http_status()? {
            401 | 403 => Some(Self::Rejected),
            400 if reports_rejected_key(err) => Some(Self::Rejected),
            429 => Some(Self::RateLimited),
            500..=599 => Some(Self::Unavailable),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::QuotaExhausted => "quota-exhausted",
            Self::RateLimited => "rate-limited",
            Self::Rejected => "key-rejected",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Reads the scrubbed body only for the fixed markers; no part of it leaves.
fn reports_rejected_key(err: &LlmError) -> bool {
    let LlmError::Provider { body, .. } = err else {
        return false;
    };
    let lower = body.to_ascii_lowercase();
    REJECTED_KEY_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

struct RotatingKey {
    api_key: Option<SecretString>,
    cooling_until: Mutex<Option<Instant>>,
}

/// The `gemini-decisions` credentials, primary first, with a shared cursor.
///
/// A keyless loopback gateway holds one entry without a key.
pub(crate) struct GeminiDecisionsKeyRotation {
    keys: Vec<RotatingKey>,
    next_ticket: AtomicUsize,
    quota_cooldown: Duration,
}

impl GeminiDecisionsKeyRotation {
    /// One credential (or none, for a keyless loopback gateway).
    pub(crate) fn single(api_key: Option<SecretString>) -> Self {
        Self {
            keys: vec![RotatingKey {
                api_key,
                cooling_until: Mutex::new(None),
            }],
            next_ticket: AtomicUsize::new(0),
            quota_cooldown: DEFAULT_QUOTA_COOLDOWN,
        }
    }

    /// Append the keys `gemini_decisions_api_key_envs` names after the
    /// primary. `quota_cooldown` is how long a key out of quota, or refused,
    /// stays out.
    ///
    /// # Errors
    /// [`LlmError::NotConfigured`] when the primary has no key (a keyless
    /// gateway would otherwise start sending credentials) or a key is blank.
    pub(crate) fn with_extra_keys(
        mut self,
        extra: Vec<SecretString>,
        quota_cooldown: Duration,
    ) -> LlmResult<Self> {
        if extra.is_empty() {
            return Ok(self);
        }
        if self.keys.iter().any(|key| key.api_key.is_none()) {
            return Err(LlmError::NotConfigured(
                "gemini_decisions_api_key_envs needs a primary Gemini Decisions credential \
                 (rerank_endpoint.api_key_env on a gateway)"
                    .into(),
            ));
        }
        if extra
            .iter()
            .any(|key| key.expose_secret().trim().is_empty())
        {
            return Err(LlmError::NotConfigured(
                "gemini_decisions_api_key_envs names an empty API key".into(),
            ));
        }
        self.keys
            .extend(extra.into_iter().map(|api_key| RotatingKey {
                api_key: Some(api_key),
                cooling_until: Mutex::new(None),
            }));
        self.quota_cooldown = quota_cooldown;
        Ok(self)
    }

    /// The key positions one search tries, in order: every live key once,
    /// starting at this search's turn. Empty when every key is cooling down.
    pub(crate) fn attempt_order(&self) -> Vec<usize> {
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let live: Vec<usize> = (0..self.keys.len())
            .filter(|&position| !key_is_cooling(&self.keys[position].cooling_until, now))
            .collect();
        if live.is_empty() {
            return live;
        }
        let start = ticket % live.len();
        (0..live.len())
            .map(|offset| live[(start + offset) % live.len()])
            .collect()
    }

    pub(crate) fn api_key(&self, position: usize) -> Option<&SecretString> {
        self.keys.get(position).and_then(|key| key.api_key.as_ref())
    }

    /// Set a failed key aside so the next searches skip it. A single key is
    /// never set aside, so today's behaviour (every search asks it) stays
    /// exactly as it was.
    pub(crate) fn set_aside(
        &self,
        position: usize,
        failure: KeyFailure,
        retry_after: Option<Duration>,
    ) {
        if self.keys.len() < 2 || position >= self.keys.len() {
            return;
        }
        let cooldown = match failure {
            KeyFailure::QuotaExhausted | KeyFailure::Rejected => {
                quota_key_hold(retry_after, self.quota_cooldown)
            }
            KeyFailure::RateLimited | KeyFailure::Unavailable => rate_limit_key_hold(retry_after),
        };
        let now = Instant::now();
        let until = extend_key_hold(&self.keys[position].cooling_until, now, cooldown);
        // The key itself is never logged, only its position: 0 is the primary
        // credential, 1.. the names in `gemini_decisions_api_key_envs`.
        warn!(
            reranker = "gemini-decisions",
            key_position = position,
            keys = self.keys.len(),
            reason = failure.as_str(),
            cooldown_secs = until.saturating_duration_since(now).as_secs(),
            "Gemini Decisions API key set aside; trying the next configured key"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rotation(keys: usize) -> GeminiDecisionsKeyRotation {
        let extra = (1..keys)
            .map(|idx| SecretString::from(format!("SYNTHETIC_KEY_{idx}")))
            .collect();
        GeminiDecisionsKeyRotation::single(Some(SecretString::from("SYNTHETIC_KEY_0")))
            .with_extra_keys(extra, Duration::from_secs(900))
            .unwrap()
    }

    fn first_keys(rotation: &GeminiDecisionsKeyRotation, searches: usize) -> Vec<usize> {
        (0..searches).map(|_| rotation.attempt_order()[0]).collect()
    }

    fn provider(status: u16, body: &str) -> LlmError {
        LlmError::Provider {
            status,
            body: body.into(),
            retry_after: None,
        }
    }

    fn cooling_secs(rotation: &GeminiDecisionsKeyRotation, position: usize) -> u64 {
        rotation.keys[position]
            .cooling_until
            .lock()
            .unwrap()
            .expect("the key is set aside")
            .saturating_duration_since(Instant::now())
            .as_secs()
    }

    #[test]
    fn searches_take_turns_across_the_keys_in_configured_order() {
        let keys = rotation(3);
        assert_eq!(first_keys(&keys, 7), [0, 1, 2, 0, 1, 2, 0]);
    }

    #[test]
    fn one_search_tries_every_live_key_once_starting_at_its_turn() {
        let keys = rotation(3);
        assert_eq!(keys.attempt_order(), [0, 1, 2]);
        assert_eq!(keys.attempt_order(), [1, 2, 0]);
        assert_eq!(keys.attempt_order(), [2, 0, 1]);
    }

    #[test]
    fn a_key_cooling_down_is_skipped_and_its_turns_spread_evenly() {
        let keys = rotation(4);
        keys.set_aside(1, KeyFailure::RateLimited, None);
        keys.set_aside(2, KeyFailure::RateLimited, None);

        let picks = first_keys(&keys, 8);
        assert!(!picks.contains(&1) && !picks.contains(&2), "{picks:?}");
        let to_first = picks.iter().filter(|&&key| key == 0).count();
        assert_eq!((to_first, picks.len() - to_first), (4, 4), "{picks:?}");
    }

    #[test]
    fn every_key_cooling_down_leaves_nothing_to_try() {
        let keys = rotation(3);
        keys.set_aside(0, KeyFailure::QuotaExhausted, None);
        keys.set_aside(1, KeyFailure::RateLimited, Some(Duration::from_secs(40)));
        keys.set_aside(2, KeyFailure::Rejected, None);

        assert!(keys.attempt_order().is_empty());
    }

    #[test]
    fn a_single_key_is_never_set_aside_so_every_search_still_asks() {
        let keys = GeminiDecisionsKeyRotation::single(Some(SecretString::from("SYNTHETIC")));
        keys.set_aside(0, KeyFailure::RateLimited, Some(Duration::from_secs(60)));
        assert!(keys.keys[0].cooling_until.lock().unwrap().is_none());
        assert_eq!(first_keys(&keys, 3), [0, 0, 0]);
    }

    #[test]
    fn cooldowns_honor_the_retry_hint_and_the_quota_window() {
        let keys = rotation(2);
        keys.set_aside(0, KeyFailure::RateLimited, Some(Duration::from_secs(32)));
        assert!((31..=32).contains(&cooling_secs(&keys, 0)));
        keys.set_aside(1, KeyFailure::RateLimited, Some(Duration::from_secs(2)));
        assert!((29..=30).contains(&cooling_secs(&keys, 1)), "floor of 30 s");

        let keys = rotation(2);
        keys.set_aside(0, KeyFailure::Rejected, None);
        assert!((899..=900).contains(&cooling_secs(&keys, 0)));
        keys.set_aside(
            1,
            KeyFailure::QuotaExhausted,
            Some(Duration::from_secs(1_800)),
        );
        assert!((1_799..=1_800).contains(&cooling_secs(&keys, 1)));
    }

    #[test]
    fn only_failures_another_key_can_fix_move_to_the_next_key() {
        const PER_MINUTE: &str = r#"{"error":{"code":429,"message":"You exceeded your current quota.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaId":"GenerateRequestsPerMinutePerProjectPerModel-FreeTier"}]}]}}"#;
        const PER_DAY: &str = r#"{"error":{"code":429,"message":"You exceeded your current quota.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]}]}}"#;
        const BAD_KEY_400: &str = r#"{"error":{"code":400,"message":"API key not valid. Please pass a valid API key.","status":"INVALID_ARGUMENT","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"API_KEY_INVALID"}]}}"#;
        const BAD_REQUEST: &str = r#"{"error":{"code":400,"message":"Invalid value at 'questions'","status":"INVALID_ARGUMENT"}}"#;
        const PRECONDITION: &str = r#"{"error":{"code":400,"message":"Billing is disabled for this project.","status":"FAILED_PRECONDITION"}}"#;
        for (err, expected) in [
            (provider(429, PER_MINUTE), Some(KeyFailure::RateLimited)),
            (provider(429, PER_DAY), Some(KeyFailure::QuotaExhausted)),
            (provider(402, "{}"), Some(KeyFailure::QuotaExhausted)),
            (
                provider(400, "Your prepayment credits are depleted."),
                Some(KeyFailure::QuotaExhausted),
            ),
            (provider(401, "{}"), Some(KeyFailure::Rejected)),
            (provider(403, "{}"), Some(KeyFailure::Rejected)),
            (provider(400, BAD_KEY_400), Some(KeyFailure::Rejected)),
            (provider(400, PRECONDITION), Some(KeyFailure::Rejected)),
            (provider(500, "{}"), Some(KeyFailure::Unavailable)),
            (provider(503, "{}"), Some(KeyFailure::Unavailable)),
            (provider(400, BAD_REQUEST), None),
            (provider(404, "{}"), None),
            (provider(307, "{}"), None),
            (LlmError::UnexpectedShape("bad answer".into()), None),
        ] {
            assert_eq!(KeyFailure::classify(&err), expected, "{err:?}");
        }
    }

    #[test]
    fn extra_keys_need_a_primary_credential_and_must_not_be_blank() {
        let extra = || vec![SecretString::from("SYNTHETIC_EXTRA")];
        let keyless = GeminiDecisionsKeyRotation::single(None)
            .with_extra_keys(extra(), DEFAULT_QUOTA_COOLDOWN);
        assert!(matches!(keyless, Err(LlmError::NotConfigured(_))));
        assert!(
            GeminiDecisionsKeyRotation::single(None)
                .with_extra_keys(Vec::new(), DEFAULT_QUOTA_COOLDOWN)
                .is_ok(),
            "no extra keys leaves a keyless loopback gateway as it was"
        );
        let blank = GeminiDecisionsKeyRotation::single(Some(SecretString::from("k")))
            .with_extra_keys(vec![SecretString::from("  ")], DEFAULT_QUOTA_COOLDOWN);
        assert!(matches!(blank, Err(LlmError::NotConfigured(_))));
    }
}
