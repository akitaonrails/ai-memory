//! Pauses of the HTTP server's session-consolidation worker: a persistent one
//! for exhausted quota and an in-memory one for a provider outage.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ai_memory_llm::{LlmError, LlmResult, ProviderConfig, ProviderOutage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::config::{Config, ConsolidationSettings};

const STATE_FILE: &str = "session-consolidation-cooldown.json";

#[derive(Deserialize, Serialize)]
struct State {
    route: [u8; 32],
    retry_at: i64,
}

/// Consecutive provider outages and the pause the last one opened. Kept in
/// memory only: a restarted server contacts the provider at once.
struct OutagePause {
    initial: Duration,
    max: Duration,
    streak: u32,
    since: Instant,
    delay: Duration,
}

pub(super) struct ConsolidationCooldown {
    path: PathBuf,
    route: [u8; 32],
    retry_at: i64,
    restart_retry_at: i64,
    quota_cooldown: Duration,
    outage: OutagePause,
}

impl ConsolidationCooldown {
    pub(super) fn open(
        data_dir: &Path,
        route: [u8; 32],
        quota_cooldown: Duration,
        settings: &ConsolidationSettings,
    ) -> Self {
        let path = data_dir.join(STATE_FILE);
        let state = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<State>(&bytes) {
                Ok(state) => Some(state),
                Err(_) => {
                    tracing::warn!("invalid session consolidation cooldown state");
                    None
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "could not read session consolidation cooldown");
                None
            }
        };
        let restart_retry_at = state
            .filter(|state| state.route == route)
            .map_or(0, |state| state.retry_at);
        Self {
            path,
            route,
            retry_at: restart_retry_at,
            restart_retry_at,
            quota_cooldown,
            outage: OutagePause {
                initial: Duration::from_secs(settings.outage_pause_initial_secs),
                max: Duration::from_secs(settings.outage_pause_max_secs),
                streak: 0,
                since: Instant::now(),
                delay: Duration::ZERO,
            },
        }
    }

    pub(super) fn billing_delays(&self, error: &LlmError) -> Option<(Duration, Duration)> {
        match error {
            LlmError::FallbackQuotaExhausted {
                retry_after,
                restart_retry_after,
                ..
            } => Some((*retry_after, *restart_retry_after)),
            error if error.is_quota_exhausted() => {
                let delay = error
                    .retry_after()
                    .unwrap_or_default()
                    .max(self.quota_cooldown)
                    .min(Duration::from_secs(3600).max(self.quota_cooldown));
                Some((delay, delay))
            }
            _ => None,
        }
    }

    pub(super) fn remaining(&self, now: i64) -> Option<Duration> {
        let quota = u64::try_from(self.retry_at.saturating_sub(now)).unwrap_or(0);
        let outage = self
            .outage
            .delay
            .saturating_sub(self.outage.since.elapsed());
        let delay = Duration::from_micros(quota).max(outage);
        (!delay.is_zero()).then_some(delay)
    }

    /// Pause the queue for a provider outage and return the pause with the
    /// number of outages in a row, this one included. The pause doubles with
    /// each of them, waits for a longer provider hint, and never exceeds the
    /// configured maximum. `None` when the operator turned the pause off.
    pub(super) fn pause_for_outage(&mut self, outage: ProviderOutage) -> Option<(Duration, u32)> {
        let pause = &mut self.outage;
        if pause.initial.is_zero() || pause.max.is_zero() {
            return None;
        }
        pause.delay = pause
            .initial
            .saturating_mul(2_u32.saturating_pow(pause.streak))
            .max(outage.retry_after.unwrap_or_default())
            .min(pause.max);
        pause.since = Instant::now();
        pause.streak = pause.streak.saturating_add(1);
        Some((pause.delay, pause.streak))
    }

    /// The provider answered: the next outage starts a new sequence.
    pub(super) fn end_outage(&mut self) {
        self.outage.streak = 0;
        self.outage.delay = Duration::ZERO;
    }

    pub(super) fn pause(&mut self, now: i64, delay: Duration, restart_delay: Duration) {
        let deadline = |delay: Duration| {
            now.saturating_add(i64::try_from(delay.as_micros()).unwrap_or(i64::MAX))
        };
        // The live chain still knows which candidates can be tried early.
        // After a restart the individual circuits are gone, so keep the
        // latest known deadline until a real queued consolidation succeeds.
        self.retry_at = deadline(delay);
        self.restart_retry_at = self.restart_retry_at.max(deadline(restart_delay));
        self.persist();
    }

    pub(super) fn clear(&mut self, now: i64) {
        if self.restart_retry_at > now {
            self.retry_at = now;
            self.restart_retry_at = now;
            self.persist();
        }
    }

    fn persist(&self) {
        let persisted = serde_json::to_vec(&State {
            route: self.route,
            retry_at: self.restart_retry_at,
        })
        .is_ok_and(|bytes| ai_memory_wiki::write_atomic(&self.path, &bytes).is_ok());
        if !persisted {
            tracing::warn!("could not persist session consolidation cooldown");
        }
    }
}

// Match the effective consolidation chain, including candidate order and the
// names of explicit credential sources. Never read or hash credential values.
pub(super) fn route_fingerprint(config: &Config) -> LlmResult<[u8; 32]> {
    let mut digest = Sha256::new();
    digest.update(b"session-consolidation-route-v1");
    let mut candidate =
        |provider: &ProviderConfig, key_env: Option<&str>, key_file: Option<&Path>| {
            let endpoint = provider
                .base_url
                .as_deref()
                .and_then(|url| reqwest::Url::parse(url).ok());
            let port = endpoint
                .as_ref()
                .and_then(reqwest::Url::port)
                .map_or_else(String::new, |port| port.to_string());
            for part in [
                provider.provider.name(),
                &provider.model,
                endpoint.as_ref().map_or("", |url| url.scheme()),
                endpoint
                    .as_ref()
                    .and_then(|url| url.host_str())
                    .unwrap_or(""),
                &port,
                endpoint.as_ref().map_or("", |url| url.path()),
                key_env.unwrap_or(""),
            ] {
                digest.update((part.len() as u64).to_le_bytes());
                digest.update(part.as_bytes());
            }
            let key_file = key_file.map_or(&[][..], |path| path.as_os_str().as_encoded_bytes());
            digest.update((key_file.len() as u64).to_le_bytes());
            digest.update(key_file);
        };
    if let Some(task) = config.llm_task_configs.get("consolidation") {
        let settings = config.llm.get("consolidation");
        let key_env = settings.and_then(|task| task.api_key_env.as_deref());
        let key_file = if key_env.is_none() {
            config.llm_api_key_file.as_deref()
        } else {
            None
        };
        candidate(&task.primary, key_env, key_file);
        for (index, provider) in task.fallbacks.iter().enumerate() {
            let key_env = settings
                .and_then(|task| task.fallbacks.get(index))
                .and_then(|profile| profile.api_key_env.as_deref());
            candidate(provider, key_env, None);
        }
    } else if let Some(primary) = config.llm_provider_config()? {
        candidate(&primary, None, config.llm_api_key_file.as_deref());
        for (provider, profile) in config
            .llm_fallback_configs
            .iter()
            .zip(&config.llm_fallbacks)
        {
            candidate(provider, profile.api_key_env.as_deref(), None);
        }
    }
    Ok(digest.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_honors_the_longest_deadline_until_a_real_success_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            ConsolidationCooldown::open(
                dir.path(),
                [0; 32],
                Duration::from_secs(15),
                &ConsolidationSettings::default(),
            )
        };
        let mut live = open();
        let short = Duration::from_secs(15);
        let long = Duration::from_secs(30);
        let short_deadline = 15_000_000;
        live.pause(0, short, long);
        assert_eq!(live.remaining(short_deadline), None);
        assert_eq!(open().remaining(short_deadline), Some(short));
        assert_eq!(open().remaining(30_000_000), None);

        // A later failed attempt can set a shorter live pause without
        // discarding a previous candidate's still-active longer deadline.
        let shorter_retry = Duration::from_secs(5);
        live.pause(short_deadline, shorter_retry, shorter_retry);
        assert_eq!(live.remaining(20_000_000), None);
        assert_eq!(open().remaining(20_000_000), Some(Duration::from_secs(10)));

        live.clear(20_000_000);
        assert_eq!(open().remaining(20_000_000), None);
    }

    fn outage(retry_after: u64) -> ProviderOutage {
        ProviderOutage {
            attempted: 1,
            refused: true,
            retry_after: Some(Duration::from_secs(retry_after)),
        }
    }

    fn with_outage_pause(dir: &Path, initial: u64, max: u64) -> ConsolidationCooldown {
        let settings = ConsolidationSettings {
            outage_pause_initial_secs: initial,
            outage_pause_max_secs: max,
            ..ConsolidationSettings::default()
        };
        ConsolidationCooldown::open(dir, [0; 32], Duration::from_secs(15), &settings)
    }

    #[tokio::test(start_paused = true)]
    async fn outage_pause_doubles_up_to_the_maximum_and_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let mut cooldown = with_outage_pause(dir.path(), 60, 600);
        for round in 0..2 {
            for (streak, seconds) in (1..).zip([60, 120, 240, 480, 600, 600]) {
                let expected = Duration::from_secs(seconds);
                assert_eq!(
                    cooldown.pause_for_outage(outage(0)),
                    Some((expected, streak)),
                    "round {round}"
                );
                assert_eq!(cooldown.remaining(0), Some(expected));
            }
            for _ in 0..100 {
                cooldown.pause_for_outage(outage(0));
            }
            assert_eq!(cooldown.remaining(0), Some(Duration::from_secs(600)));
            tokio::time::advance(Duration::from_secs(599)).await;
            assert_eq!(cooldown.remaining(0), Some(Duration::from_secs(1)));
            tokio::time::advance(Duration::from_secs(1)).await;
            assert_eq!(cooldown.remaining(0), None);
            cooldown.end_outage();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn outage_pause_honors_the_retry_hint_up_to_the_maximum() {
        let dir = tempfile::tempdir().unwrap();
        for (initial, max, hint, expected) in [
            (60, 600, 90, 90),
            (60, 600, 30, 60),
            (60, 600, 3600, 600),
            (60, 45, 0, 45),
            (u64::MAX, u64::MAX, 0, u64::MAX),
        ] {
            let mut cooldown = with_outage_pause(dir.path(), initial, max);
            let expected = Duration::from_secs(expected);
            assert_eq!(
                cooldown.pause_for_outage(outage(hint)),
                Some((expected, 1)),
                "{initial}..{max}, hint {hint}"
            );
        }
        for (initial, max) in [(0, 600), (60, 0), (0, 0)] {
            let mut off = with_outage_pause(dir.path(), initial, max);
            assert_eq!(off.pause_for_outage(outage(90)), None);
            assert_eq!(off.remaining(0), None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn outage_and_quota_pauses_overlap_and_only_quota_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut cooldown = with_outage_pause(dir.path(), 60, 600);
        cooldown.pause_for_outage(outage(0));
        assert_eq!(with_outage_pause(dir.path(), 60, 600).remaining(0), None);
        let quota = Duration::from_secs(300);
        cooldown.pause(0, quota, quota);
        assert_eq!(cooldown.remaining(0), Some(quota));
        cooldown.end_outage();
        assert_eq!(cooldown.remaining(0), Some(quota));
        assert_eq!(
            with_outage_pause(dir.path(), 60, 600).remaining(0),
            Some(quota)
        );
    }

    #[test]
    fn route_fingerprint_covers_endpoint_and_ignores_url_credentials() {
        let mut config = Config {
            llm_provider: Some("openai".into()),
            llm_base_url: Some("https://fake-user:fake-secret@example.invalid/v1?key=fake".into()),
            ..Config::default()
        };
        let route = route_fingerprint(&config).unwrap();
        config.llm_base_url =
            Some("https://different-user:different-secret@example.invalid/v1?key=other".into());
        assert_eq!(route_fingerprint(&config).unwrap(), route);
        config.llm_base_url = Some("https://example.invalid/v2".into());
        assert_ne!(route_fingerprint(&config).unwrap(), route);
    }
}
