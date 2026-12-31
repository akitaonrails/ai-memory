//! Passive provider-health recording wrappers.
//!
//! These wrappers never probe providers on their own. They only record
//! the result of calls the server was already going to make.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use ai_memory_core::sanitize::Sanitizer;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::embedding::Embedder;
use crate::error::{LlmError, LlmResult};
use crate::provider::LlmProvider;
use crate::routes::LlmProviders;
use crate::scheduler::{LlmSchedulerSnapshot, LlmSlotScheduler, ScheduledLlmProvider};
use crate::types::{
    ChatRequest, ChatResponse, LlmOperationId, LlmSubject, LlmWorkload, StructuredResponse, Usage,
};

const MAX_ERROR_MESSAGE_CHARS: usize = 1024;

/// Maximum number of recent LLM runs retained in memory for `/admin/status` and `/web/health`.
pub const MAX_RECENT_LLM_RUNS: usize = 50;

/// Redacted, content-free outcome of one LLM invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LlmRunOutcome {
    /// Provider answered successfully.
    Succeeded,
    /// Provider answered HTTP 429 (transient rate limit, not quota exhaustion).
    RateLimited,
    /// Provider reported credit, quota, or billing exhaustion.
    QuotaExhausted,
    /// Any other provider, transport, auth, or schema error.
    Failed,
}

impl LlmRunOutcome {
    /// Canonical kebab-case wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::RateLimited => "rate-limited",
            Self::QuotaExhausted => "quota-exhausted",
            Self::Failed => "failed",
        }
    }
}

/// Content-free metadata for one completed LLM invocation.
///
/// Records closed workload and priority labels, optional scope identifiers
/// (`workspace`, `project`), timing, outcome class, and optional HTTP status,
/// never prompt text, page content, response bodies, secrets, or usernames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmRunRecord {
    /// Closed workload label (`LlmWorkload::as_str`).
    pub workload: String,
    /// Scheduling priority class (`"foreground"` or `"background"`).
    pub priority: String,
    /// Workspace identifier when the call site attached one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Project identifier when the call site attached one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Unix epoch milliseconds when the invocation started.
    pub started_at_ms: i64,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Redacted outcome classification.
    pub outcome: LlmRunOutcome,
    /// HTTP status code when a failed call carried one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

fn classify_run_result<T>(result: &LlmResult<T>) -> (LlmRunOutcome, Option<u16>) {
    match result {
        Ok(_) => (LlmRunOutcome::Succeeded, None),
        Err(err) if err.is_quota_exhausted() => (LlmRunOutcome::QuotaExhausted, err.http_status()),
        Err(err) if err.http_status() == Some(429) => (LlmRunOutcome::RateLimited, Some(429)),
        Err(err) => (LlmRunOutcome::Failed, err.http_status()),
    }
}

fn push_recent_run(ring: &Mutex<VecDeque<LlmRunRecord>>, record: LlmRunRecord) {
    let mut guard = ring.lock().unwrap_or_else(|e| e.into_inner());
    guard.push_front(record);
    while guard.len() > MAX_RECENT_LLM_RUNS {
        guard.pop_back();
    }
}

/// Process-scoped health recorder for the configured provider roles.
#[derive(Clone, Default)]
pub struct ProviderHealth {
    llm: ProviderRoleHealth,
    llm_workloads: LlmWorkloadHealth,
    direct_rerank_recording: Arc<AtomicBool>,
    embedding: ProviderRoleHealth,
    /// The configured LLM provider, held only so `snapshot()` can read its
    /// [`LlmProvider::candidate_health`] — a plain provider always returns
    /// empty here, a [`crate::fallback::FallbackLlmProvider`] returns its
    /// ordered candidate list. Never dereferenced for anything but that
    /// read, so this adds no behavior beyond passive reporting.
    llm_provider: Arc<Mutex<Option<Arc<dyn LlmProvider>>>>,
    llm_overrides: Arc<Mutex<HashMap<LlmWorkload, LlmOverrideHealth>>>,
    scheduler: Arc<Mutex<Option<LlmSlotScheduler>>>,
    recent_runs: Arc<Mutex<VecDeque<LlmRunRecord>>>,
}

struct LlmOverrideHealth {
    provider: Arc<dyn LlmProvider>,
    health: ProviderRoleHealth,
}

impl ProviderHealth {
    /// Return a serializable snapshot of the latest recorded state.
    #[must_use]
    pub fn snapshot(&self) -> ProviderHealthSnapshot {
        let llm_candidates = self
            .llm_provider
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|provider| provider.candidate_health())
            .unwrap_or_default();
        let overrides = self.llm_overrides.lock().unwrap_or_else(|e| e.into_inner());
        let llm_task_chains = LlmWorkload::ALL
            .iter()
            .filter_map(|task| {
                let LlmOverrideHealth { provider, health } = overrides.get(task)?;
                Some(LlmTaskChainHealthSnapshot {
                    task: *task,
                    provider: provider.name().to_owned(),
                    model: provider.model().to_owned(),
                    status: health.snapshot().status,
                    candidates: provider.candidate_health(),
                })
            })
            .collect();
        let llm = self.llm.snapshot();
        let (llm_workloads, llm_workloads_started_ms) = if llm.status
            == ProviderHealthStatus::Disabled
            && overrides.is_empty()
            && !self.direct_rerank_recording.load(Ordering::Relaxed)
        {
            (Vec::new(), None)
        } else {
            let (rows, started_ms) = self.llm_workloads.snapshot();
            (rows, Some(started_ms))
        };
        let llm_scheduler = self
            .scheduler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(LlmSlotScheduler::snapshot);
        let recent_runs = self
            .recent_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect();
        ProviderHealthSnapshot {
            llm,
            llm_candidates,
            llm_task_chains,
            llm_workloads,
            llm_workloads_started_ms,
            llm_scheduler,
            recent_runs,
            embedding: self.embedding.snapshot(),
        }
    }

    /// Attach a shared [`LlmSlotScheduler`] so snapshots expose live slot state.
    pub fn set_scheduler(&self, scheduler: LlmSlotScheduler) {
        *self.scheduler.lock().unwrap_or_else(|e| e.into_inner()) = Some(scheduler);
    }

    /// Record direct rerank consumption even when the answer is invalid or refused.
    /// This does not configure or probe a generative provider.
    pub fn record_rerank_result<T>(
        &self,
        elapsed: Duration,
        estimated_input_tokens: u64,
        result: &LlmResult<T>,
        reported_usage: Option<Usage>,
    ) {
        self.direct_rerank_recording.store(true, Ordering::Relaxed);
        let duration_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let started_at_ms = Timestamp::now()
            .as_millisecond()
            .saturating_sub(i64::try_from(duration_ms).unwrap_or(i64::MAX));
        let (outcome, status) = classify_run_result(result);
        push_recent_run(
            &self.recent_runs,
            LlmRunRecord {
                workload: LlmWorkload::Rerank.as_str().to_owned(),
                priority: "foreground".to_owned(),
                workspace: None,
                project: None,
                started_at_ms,
                duration_ms,
                outcome,
                status,
            },
        );
        self.llm_workloads.record_with_usage(
            LlmWorkload::Rerank,
            elapsed,
            estimated_input_tokens,
            result,
            |_| 0,
            reported_usage,
        );
    }

    /// Mark the LLM role as configured and wrap it with passive recording.
    #[must_use]
    pub fn wrap_llm_provider(
        &self,
        inner: Arc<dyn LlmProvider>,
        provider: impl Into<String>,
        model: impl Into<String>,
        retry_hint: Option<String>,
    ) -> Arc<dyn LlmProvider> {
        let health = self.llm.clone();
        health.configure(provider.into(), model.into(), None, retry_hint);
        self.llm_workloads.reset();
        self.recent_runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self.llm_provider.lock().unwrap_or_else(|e| e.into_inner()) = Some(inner.clone());
        Arc::new(HealthRecordingLlmProvider {
            inner,
            health,
            workloads: self.llm_workloads.clone(),
            recent_runs: self.recent_runs.clone(),
        })
    }

    /// Wrap every configured route, keeping task chains and global health separate.
    #[must_use]
    pub fn wrap_llm_providers(
        &self,
        providers: LlmProviders,
        retry_hint: Option<String>,
    ) -> LlmProviders {
        let default = providers.default.map(|provider| {
            let name = provider.name().to_owned();
            let model = provider.model().to_owned();
            self.wrap_llm_provider(provider, name, model, retry_hint)
        });
        if default.is_none() {
            self.llm_workloads.reset();
            self.recent_runs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            *self.llm_provider.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *self.llm.state.lock().unwrap_or_else(|e| e.into_inner()) =
                ProviderRoleState::disabled();
        }
        let mut registered = self.llm_overrides.lock().unwrap_or_else(|e| e.into_inner());
        registered.clear();
        let overrides = providers
            .overrides
            .into_iter()
            .map(|(task, inner)| {
                let health = ProviderRoleHealth::default();
                health.configure(
                    inner.name().to_owned(),
                    inner.model().to_owned(),
                    None,
                    None,
                );
                registered.insert(
                    task,
                    LlmOverrideHealth {
                        provider: inner.clone(),
                        health: health.clone(),
                    },
                );
                let wrapped: Arc<dyn LlmProvider> = Arc::new(HealthRecordingLlmProvider {
                    inner,
                    health,
                    workloads: self.llm_workloads.clone(),
                    recent_runs: self.recent_runs.clone(),
                });
                (task, wrapped)
            })
            .collect();
        LlmProviders { default, overrides }
    }

    /// Wrap every configured route with passive health recording and one shared
    /// [`LlmSlotScheduler`] enforcing global and per-project concurrency limits.
    #[must_use]
    pub fn wrap_llm_providers_scheduled(
        &self,
        providers: LlmProviders,
        retry_hint: Option<String>,
        scheduler: LlmSlotScheduler,
    ) -> LlmProviders {
        let wrapped = self.wrap_llm_providers(providers, retry_hint);
        if !wrapped.is_configured() {
            *self.scheduler.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return wrapped;
        }
        self.set_scheduler(scheduler.clone());
        let default = wrapped.default.map(|inner| {
            Arc::new(ScheduledLlmProvider::new(inner, scheduler.clone())) as Arc<dyn LlmProvider>
        });
        let overrides = wrapped
            .overrides
            .into_iter()
            .map(|(task, inner)| {
                let scheduled: Arc<dyn LlmProvider> =
                    Arc::new(ScheduledLlmProvider::new(inner, scheduler.clone()));
                (task, scheduled)
            })
            .collect();
        LlmProviders { default, overrides }
    }

    /// Mark the embedding role as configured and wrap it with passive recording.
    #[must_use]
    pub fn wrap_embedder(
        &self,
        inner: Arc<dyn Embedder>,
        provider: impl Into<String>,
        model: impl Into<String>,
        dim: u32,
    ) -> Arc<dyn Embedder> {
        let health = self.embedding.clone();
        health.configure(provider.into(), model.into(), Some(dim), None);
        Arc::new(HealthRecordingEmbedder { inner, health })
    }
}

/// Wire-format provider-health status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderHealthStatus {
    /// The role has no provider configured.
    #[default]
    Disabled,
    /// The role is configured, but no provider call has happened in this process.
    Unknown,
    /// The last provider call succeeded.
    Ok,
    /// The last provider call failed.
    Error,
}

impl ProviderHealthStatus {
    /// Canonical kebab-case wire string.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Unknown => "unknown",
            Self::Ok => "ok",
            Self::Error => "error",
        }
    }
}

/// Wire-format health snapshot for all provider roles.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderHealthSnapshot {
    /// LLM provider role.
    pub llm: ProviderRoleHealthSnapshot,
    /// Ordered LLM fallback-chain candidate state (`llm_fallbacks`), in
    /// declaration order (index 0 is the primary provider). Empty for a
    /// single configured provider or no provider at all.
    /// `#[serde(default)]` so a response from a server built before this
    /// field existed still deserializes for a newer CLI.
    #[serde(default)]
    pub llm_candidates: Vec<CandidateHealth>,
    /// Passive per-workload LLM counts, latency, token estimates, reported
    /// usage and last outcome. Empty when no LLM provider is configured.
    #[serde(default)]
    pub llm_workloads: Vec<LlmWorkloadHealthSnapshot>,
    /// Unix milliseconds when the `llm_workloads` counters started. They
    /// reset on restart, so two snapshots measure one window only when this
    /// value matches. `None` when `llm_workloads` is empty, and from a server
    /// built before the field existed.
    #[serde(default)]
    pub llm_workloads_started_ms: Option<u64>,
    /// Health of independently configured task chains, in stable task order.
    #[serde(default)]
    pub llm_task_chains: Vec<LlmTaskChainHealthSnapshot>,
    /// Instantaneous LLM slot scheduler telemetry when a scheduler is attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_scheduler: Option<LlmSchedulerSnapshot>,
    /// Bounded newest-first content-free ring of recent LLM runs (max 50).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_runs: Vec<LlmRunRecord>,
    /// Embedding provider role.
    pub embedding: ProviderRoleHealthSnapshot,
}

/// Passive health for an explicitly configured task provider chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmTaskChainHealthSnapshot {
    /// Task selecting this chain.
    pub task: LlmWorkload,
    /// Primary provider.
    pub provider: String,
    /// Primary model.
    pub model: String,
    /// Most recent chain call status.
    pub status: ProviderHealthStatus,
    /// Per-candidate circuit and outcome state.
    pub candidates: Vec<CandidateHealth>,
}

/// Passive process-lifetime telemetry for one closed LLM workload label.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmWorkloadHealthSnapshot {
    /// Why ai-memory made these calls.
    pub workload: LlmWorkload,
    /// Provider-interface invocations, including errors. Candidate attempts
    /// inside one fallback-chain invocation remain one call; an outer caller
    /// that deliberately retries makes another invocation.
    pub calls: u64,
    /// Successful provider-interface invocations.
    pub successes: u64,
    /// Failed provider-interface invocations.
    pub errors: u64,
    /// Total wall time across calls, in microseconds.
    pub latency_total_us: u64,
    /// Slowest observed call, in microseconds.
    pub latency_max_us: u64,
    /// Upper bound of the bucket containing p50. `None` means no calls or a
    /// value above the largest fixed bucket (10 seconds).
    pub latency_p50_upper_us: Option<u64>,
    /// Upper bound of the bucket containing p95, with the same `None`
    /// semantics as p50.
    pub latency_p95_upper_us: Option<u64>,
    /// Coarse four-characters-per-token input estimate for every call.
    pub estimated_input_tokens: u64,
    /// Coarse four-characters-per-token output estimate for successful calls.
    pub estimated_output_tokens: u64,
    /// Provider-reported input tokens when the provider returned usage.
    pub reported_input_tokens: u64,
    /// Provider-reported output tokens when the provider returned usage.
    pub reported_output_tokens: u64,
    /// Calls for which the provider returned token usage.
    pub usage_reported_calls: u64,
    /// Outcome of the most recent call, or `unknown` before the first call.
    pub status: ProviderHealthStatus,
    /// Time of the most recent call.
    pub last_call_at: Option<Timestamp>,
    /// Time of the most recent success.
    pub last_success_at: Option<Timestamp>,
    /// Time of the most recent error.
    pub last_error_at: Option<Timestamp>,
    /// Redacted error class for the most recent error.
    pub last_error_class: Option<String>,
    /// HTTP status for the most recent error, when one existed.
    pub last_error_status: Option<u16>,
}

/// One candidate's passive health state in an ordered LLM fallback chain.
/// See `docs/llm-provider-fallback.md`. Every entry here is by construction
/// a configured chain member; redaction is total — only labels, timestamps,
/// an HTTP status, and a short error class are recorded, never a response
/// body or credential.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateHealth {
    /// Candidate provider label.
    pub provider: String,
    /// Candidate model id.
    pub model: String,
    /// Whether this candidate answered the most recently completed chain
    /// call.
    pub last_selected: bool,
    /// Timestamp of the last call this candidate answered successfully.
    pub last_success_at: Option<Timestamp>,
    /// Timestamp of the last call this candidate failed.
    pub last_error_at: Option<Timestamp>,
    /// HTTP status captured from the last error, when available.
    pub last_error_status: Option<u16>,
    /// Redacted error class captured from the last error
    /// ([`LlmError::class`]), never a response body or secret.
    pub last_error_class: Option<String>,
    /// When this candidate's circuit reopens, if a transient failure or
    /// exhausted credit/quota has it currently open. `None` once the
    /// cooldown has elapsed, even if no later call has explicitly closed it.
    pub circuit_open_until: Option<Timestamp>,
    /// Why the circuit is open while [`Self::circuit_open_until`] is set:
    /// `transient` or `quota-exhausted` ([`crate::FailoverClass::as_str`]).
    /// Absent from an older server's payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit_reason: Option<String>,
}

/// Wire-format health snapshot for one provider role.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderRoleHealthSnapshot {
    /// Current role status.
    pub status: ProviderHealthStatus,
    /// Configured provider label, when the role is enabled.
    pub provider: Option<String>,
    /// Configured model, when the role is enabled.
    pub model: Option<String>,
    /// Configured embedding dimensionality. Only set for the embedding role.
    pub dim: Option<u32>,
    /// Timestamp of the last provider call, successful or failed.
    pub last_call_at: Option<Timestamp>,
    /// Timestamp of the last successful provider call.
    pub last_success_at: Option<Timestamp>,
    /// Timestamp of the last failed provider call.
    pub last_error_at: Option<Timestamp>,
    /// HTTP status captured from the last error, when available.
    pub last_error_status: Option<u16>,
    /// Truncated message captured from the last error, with credential
    /// material scrubbed, when available.
    pub last_error_message: Option<String>,
    /// Manual retry command hint. Set only for LLM provider errors.
    pub retry_hint: Option<String>,
}

impl Default for ProviderRoleHealthSnapshot {
    fn default() -> Self {
        Self {
            status: ProviderHealthStatus::Disabled,
            provider: None,
            model: None,
            dim: None,
            last_call_at: None,
            last_success_at: None,
            last_error_at: None,
            last_error_status: None,
            last_error_message: None,
            retry_hint: None,
        }
    }
}

#[derive(Clone)]
struct ProviderRoleHealth {
    state: Arc<Mutex<ProviderRoleState>>,
}

impl Default for ProviderRoleHealth {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(ProviderRoleState::disabled())),
        }
    }
}

impl ProviderRoleHealth {
    fn configure(
        &self,
        provider: String,
        model: String,
        dim: Option<u32>,
        retry_hint: Option<String>,
    ) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) =
            ProviderRoleState::configured(provider, model, dim, retry_hint);
    }

    fn snapshot(&self) -> ProviderRoleHealthSnapshot {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot()
    }

    fn record_result<T>(&self, result: &LlmResult<T>) {
        match result {
            Ok(_) => self.record_success(),
            Err(err) => self.record_error(err),
        }
    }

    fn record_success(&self) {
        let now = Timestamp::now();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.status = ProviderHealthStatus::Ok;
        state.last_call_at = Some(now);
        state.last_success_at = Some(now);
        state.last_error_at = None;
        state.last_error_status = None;
        state.last_error_message = None;
    }

    fn record_error(&self, err: &LlmError) {
        let now = Timestamp::now();
        let (status, message) = error_status_and_message(err);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.status = ProviderHealthStatus::Error;
        state.last_call_at = Some(now);
        state.last_error_at = Some(now);
        state.last_error_status = status;
        state.last_error_message = Some(message);
    }
}

#[derive(Clone)]
struct ProviderRoleState {
    status: ProviderHealthStatus,
    provider: Option<String>,
    model: Option<String>,
    dim: Option<u32>,
    last_call_at: Option<Timestamp>,
    last_success_at: Option<Timestamp>,
    last_error_at: Option<Timestamp>,
    last_error_status: Option<u16>,
    last_error_message: Option<String>,
    retry_hint: Option<String>,
}

impl ProviderRoleState {
    fn disabled() -> Self {
        Self {
            status: ProviderHealthStatus::Disabled,
            provider: None,
            model: None,
            dim: None,
            last_call_at: None,
            last_success_at: None,
            last_error_at: None,
            last_error_status: None,
            last_error_message: None,
            retry_hint: None,
        }
    }

    fn configured(
        provider: String,
        model: String,
        dim: Option<u32>,
        retry_hint: Option<String>,
    ) -> Self {
        Self {
            status: ProviderHealthStatus::Unknown,
            provider: Some(provider),
            model: Some(model),
            dim,
            last_call_at: None,
            last_success_at: None,
            last_error_at: None,
            last_error_status: None,
            last_error_message: None,
            retry_hint,
        }
    }

    fn snapshot(&self) -> ProviderRoleHealthSnapshot {
        ProviderRoleHealthSnapshot {
            status: self.status,
            provider: self.provider.clone(),
            model: self.model.clone(),
            dim: self.dim,
            last_call_at: self.last_call_at,
            last_success_at: self.last_success_at,
            last_error_at: self.last_error_at,
            last_error_status: self.last_error_status,
            last_error_message: self.last_error_message.clone(),
            retry_hint: if self.status == ProviderHealthStatus::Error {
                self.retry_hint.clone()
            } else {
                None
            },
        }
    }
}

const LLM_WORKLOAD_BUCKETS: usize = ai_memory_core::LATENCY_BUCKET_BOUNDS_US.len() + 1;

#[derive(Clone, Default)]
struct LlmWorkloadHealth {
    state: Arc<Mutex<LlmWorkloadCounters>>,
}

/// Every workload's counters and when they started, under one lock so a
/// snapshot never pairs counters with the start time of another reset.
struct LlmWorkloadCounters {
    started_ms: u64,
    rows: [LlmWorkloadState; LlmWorkload::ALL.len()],
}

impl Default for LlmWorkloadCounters {
    fn default() -> Self {
        Self {
            started_ms: u64::try_from(Timestamp::now().as_millisecond()).unwrap_or(0),
            rows: std::array::from_fn(|_| LlmWorkloadState::default()),
        }
    }
}

impl LlmWorkloadHealth {
    fn reset(&self) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = LlmWorkloadCounters::default();
    }

    fn record<T>(
        &self,
        workload: LlmWorkload,
        elapsed: Duration,
        estimated_input_tokens: u64,
        result: &LlmResult<T>,
        estimated_output_tokens: impl FnOnce(&T) -> u64,
        reported_usage: impl FnOnce(&T) -> Option<Usage>,
    ) {
        let usage = result.as_ref().ok().and_then(reported_usage);
        self.record_with_usage(
            workload,
            elapsed,
            estimated_input_tokens,
            result,
            estimated_output_tokens,
            usage,
        );
    }

    fn record_with_usage<T>(
        &self,
        workload: LlmWorkload,
        elapsed: Duration,
        estimated_input_tokens: u64,
        result: &LlmResult<T>,
        estimated_output_tokens: impl FnOnce(&T) -> u64,
        reported_usage: Option<Usage>,
    ) {
        let now = Timestamp::now();
        let elapsed_us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let mut counters = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let state = &mut counters.rows[workload.index()];
        state.calls = state.calls.saturating_add(1);
        state.latency_total_us = state.latency_total_us.saturating_add(elapsed_us);
        state.latency_max_us = state.latency_max_us.max(elapsed_us);
        let bucket = ai_memory_core::LATENCY_BUCKET_BOUNDS_US
            .iter()
            .position(|bound| elapsed_us <= *bound)
            .unwrap_or(LLM_WORKLOAD_BUCKETS - 1);
        state.latency_buckets[bucket] = state.latency_buckets[bucket].saturating_add(1);
        state.estimated_input_tokens = state
            .estimated_input_tokens
            .saturating_add(estimated_input_tokens);
        state.last_call_at = Some(now);
        if let Some(usage) = reported_usage {
            state.usage_reported_calls = state.usage_reported_calls.saturating_add(1);
            state.reported_input_tokens = state
                .reported_input_tokens
                .saturating_add(u64::from(usage.input_tokens));
            state.reported_output_tokens = state
                .reported_output_tokens
                .saturating_add(u64::from(usage.output_tokens));
        }
        match result {
            Ok(output) => {
                state.successes = state.successes.saturating_add(1);
                state.estimated_output_tokens = state
                    .estimated_output_tokens
                    .saturating_add(estimated_output_tokens(output));
                state.status = ProviderHealthStatus::Ok;
                state.last_success_at = Some(now);
            }
            Err(error) => {
                state.errors = state.errors.saturating_add(1);
                state.status = ProviderHealthStatus::Error;
                state.last_error_at = Some(now);
                state.last_error_class = Some(error.class().to_owned());
                state.last_error_status = error.http_status();
            }
        }
    }

    /// The rows in [`LlmWorkload::ALL`] order and when their counters started.
    fn snapshot(&self) -> (Vec<LlmWorkloadHealthSnapshot>, u64) {
        let counters = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let rows = LlmWorkload::ALL
            .iter()
            .copied()
            .map(|workload| counters.rows[workload.index()].snapshot(workload))
            .collect();
        (rows, counters.started_ms)
    }
}

#[derive(Clone)]
struct LlmWorkloadState {
    calls: u64,
    successes: u64,
    errors: u64,
    latency_buckets: [u64; LLM_WORKLOAD_BUCKETS],
    latency_total_us: u64,
    latency_max_us: u64,
    estimated_input_tokens: u64,
    estimated_output_tokens: u64,
    reported_input_tokens: u64,
    reported_output_tokens: u64,
    usage_reported_calls: u64,
    status: ProviderHealthStatus,
    last_call_at: Option<Timestamp>,
    last_success_at: Option<Timestamp>,
    last_error_at: Option<Timestamp>,
    last_error_class: Option<String>,
    last_error_status: Option<u16>,
}

impl Default for LlmWorkloadState {
    fn default() -> Self {
        Self {
            calls: 0,
            successes: 0,
            errors: 0,
            latency_buckets: [0; LLM_WORKLOAD_BUCKETS],
            latency_total_us: 0,
            latency_max_us: 0,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            reported_input_tokens: 0,
            reported_output_tokens: 0,
            usage_reported_calls: 0,
            status: ProviderHealthStatus::Unknown,
            last_call_at: None,
            last_success_at: None,
            last_error_at: None,
            last_error_class: None,
            last_error_status: None,
        }
    }
}

impl LlmWorkloadState {
    fn snapshot(&self, workload: LlmWorkload) -> LlmWorkloadHealthSnapshot {
        LlmWorkloadHealthSnapshot {
            workload,
            calls: self.calls,
            successes: self.successes,
            errors: self.errors,
            latency_total_us: self.latency_total_us,
            latency_max_us: self.latency_max_us,
            latency_p50_upper_us: percentile_upper_bound(&self.latency_buckets, self.calls, 50),
            latency_p95_upper_us: percentile_upper_bound(&self.latency_buckets, self.calls, 95),
            estimated_input_tokens: self.estimated_input_tokens,
            estimated_output_tokens: self.estimated_output_tokens,
            reported_input_tokens: self.reported_input_tokens,
            reported_output_tokens: self.reported_output_tokens,
            usage_reported_calls: self.usage_reported_calls,
            status: self.status,
            last_call_at: self.last_call_at,
            last_success_at: self.last_success_at,
            last_error_at: self.last_error_at,
            last_error_class: self.last_error_class.clone(),
            last_error_status: self.last_error_status,
        }
    }
}

fn percentile_upper_bound(
    buckets: &[u64; LLM_WORKLOAD_BUCKETS],
    count: u64,
    percentile: u64,
) -> Option<u64> {
    if count == 0 {
        return None;
    }
    let target = count.saturating_mul(percentile).div_ceil(100).max(1);
    let mut cumulative = 0_u64;
    for (bound, bucket) in ai_memory_core::LATENCY_BUCKET_BOUNDS_US.iter().zip(buckets) {
        cumulative = cumulative.saturating_add(*bucket);
        if cumulative >= target {
            return Some(*bound);
        }
    }
    None
}

fn estimate_request_tokens(request: &ChatRequest) -> u64 {
    let chars = request
        .system
        .as_deref()
        .map_or(0, |value| value.chars().count())
        + request
            .messages
            .iter()
            .map(|message| message.content.chars().count())
            .sum::<usize>();
    u64::try_from(chars.div_ceil(4)).unwrap_or(u64::MAX)
}

fn estimate_text_tokens(text: &str) -> u64 {
    u64::try_from(text.chars().count().div_ceil(4)).unwrap_or(u64::MAX)
}

fn estimate_json_tokens(value: &serde_json::Value) -> u64 {
    estimate_text_tokens(&value.to_string())
}

fn estimate_structured_input_tokens(request: &ChatRequest, schema: &serde_json::Value) -> u64 {
    estimate_request_tokens(request).saturating_add(estimate_json_tokens(schema))
}

struct HealthRecordingLlmProvider {
    inner: Arc<dyn LlmProvider>,
    health: ProviderRoleHealth,
    workloads: LlmWorkloadHealth,
    recent_runs: Arc<Mutex<VecDeque<LlmRunRecord>>>,
}

impl HealthRecordingLlmProvider {
    #[allow(clippy::too_many_arguments)]
    fn record<T>(
        &self,
        workload: LlmWorkload,
        subject: Option<LlmSubject>,
        started_at_ms: i64,
        started: Instant,
        estimated_input: u64,
        result: &LlmResult<T>,
        output_tokens: impl FnOnce(&T) -> u64,
        usage: impl FnOnce(&T) -> Option<Usage>,
    ) {
        let elapsed = started.elapsed();
        let duration_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let (outcome, status) = classify_run_result(result);
        let (workspace, project) = match subject {
            Some(s) => (s.workspace, s.project),
            None => (None, None),
        };
        push_recent_run(
            &self.recent_runs,
            LlmRunRecord {
                workload: workload.as_str().to_owned(),
                priority: if workload.is_foreground() {
                    "foreground"
                } else {
                    "background"
                }
                .to_owned(),
                workspace,
                project,
                started_at_ms,
                duration_ms,
                outcome,
                status,
            },
        );
        self.health.record_result(result);
        self.workloads.record(
            workload,
            elapsed,
            estimated_input,
            result,
            output_tokens,
            usage,
        );
    }
}

#[async_trait]
impl LlmProvider for HealthRecordingLlmProvider {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn model(&self) -> &str {
        self.inner.model()
    }

    async fn complete(&self, request: ChatRequest) -> LlmResult<ChatResponse> {
        let estimated_input = estimate_request_tokens(&request);
        let started_at_ms = Timestamp::now().as_millisecond();
        let started = Instant::now();
        let result = self.inner.complete(request).await;
        self.record(
            LlmWorkload::Unspecified,
            None,
            started_at_ms,
            started,
            estimated_input,
            &result,
            |response| estimate_text_tokens(&response.text),
            |response| response.usage,
        );
        result
    }

    // The operation-id variants must be forwarded, not left to the trait
    // defaults: those call `self.complete*`, which drops the caller's id, so
    // the inner provider would mint a fresh one per call and every retry of
    // one logical operation would look unrelated on the wire.
    async fn complete_with_operation_id(
        &self,
        request: ChatRequest,
        operation_id: LlmOperationId,
    ) -> LlmResult<ChatResponse> {
        let estimated_input = estimate_request_tokens(&request);
        let started_at_ms = Timestamp::now().as_millisecond();
        let started = Instant::now();
        let workload = operation_id.workload();
        let subject = operation_id.subject().cloned();
        let result = self
            .inner
            .complete_with_operation_id(request, operation_id)
            .await;
        self.record(
            workload,
            subject,
            started_at_ms,
            started,
            estimated_input,
            &result,
            |response| estimate_text_tokens(&response.text),
            |response| response.usage,
        );
        result
    }

    async fn complete_structured_raw(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
    ) -> LlmResult<serde_json::Value> {
        Ok(self
            .complete_structured_with_usage(request, schema, None)
            .await?
            .value)
    }

    async fn complete_structured_raw_with_operation_id(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
        operation_id: LlmOperationId,
    ) -> LlmResult<serde_json::Value> {
        Ok(self
            .complete_structured_with_usage(request, schema, Some(operation_id))
            .await?
            .value)
    }

    async fn complete_structured_with_usage(
        &self,
        request: ChatRequest,
        schema: serde_json::Value,
        operation_id: Option<LlmOperationId>,
    ) -> LlmResult<StructuredResponse> {
        let estimated_input = estimate_structured_input_tokens(&request, &schema);
        let started_at_ms = Timestamp::now().as_millisecond();
        let started = Instant::now();
        let workload = operation_id
            .as_ref()
            .map_or(LlmWorkload::Unspecified, LlmOperationId::workload);
        let subject = operation_id
            .as_ref()
            .and_then(LlmOperationId::subject)
            .cloned();
        let result = self
            .inner
            .complete_structured_with_usage(request, schema, operation_id)
            .await;
        self.record(
            workload,
            subject,
            started_at_ms,
            started,
            estimated_input,
            &result,
            |response| estimate_json_tokens(&response.value),
            |response| response.usage,
        );
        result
    }

    fn candidate_health(&self) -> Vec<CandidateHealth> {
        self.inner.candidate_health()
    }
}

struct HealthRecordingEmbedder {
    inner: Arc<dyn Embedder>,
    health: ProviderRoleHealth,
}

#[async_trait]
impl Embedder for HealthRecordingEmbedder {
    fn provider(&self) -> &'static str {
        self.inner.provider()
    }

    fn model(&self) -> &str {
        self.inner.model()
    }

    fn model_identity(&self) -> String {
        // Not the default (`self.model().to_string()`): every configured
        // embedder is wrapped in this type before being handed to the rest
        // of the server (`serve.rs`'s `wrap_embedder`), so without this
        // override every caller of `model_identity` — the refuse-on-mismatch
        // check, backfill, retrieval, cleanup — would silently see the
        // wire model name instead of the inner embedder's actual document-
        // prefix-aware identity.
        self.inner.model_identity()
    }

    fn dim(&self) -> u32 {
        self.inner.dim()
    }

    async fn embed(&self, text: &str) -> LlmResult<Vec<f32>> {
        let result = self.inner.embed(text).await;
        self.health.record_result(&result);
        result
    }

    async fn embed_document(&self, text: &str) -> LlmResult<Vec<f32>> {
        let result = self.inner.embed_document(text).await;
        self.health.record_result(&result);
        result
    }

    async fn embed_query(&self, text: &str) -> LlmResult<Vec<f32>> {
        let result = self.inner.embed_query(text).await;
        self.health.record_result(&result);
        result
    }
}

/// The HTTP status and a bounded, redacted message for `err`.
///
/// The admin `llm-test` route answers with this so a server-side probe reports
/// the same error class the health snapshot records, never the provider's full
/// body (#1639).
#[must_use]
pub fn error_status_and_message(err: &LlmError) -> (Option<u16>, String) {
    match err {
        LlmError::Http(e) => (
            e.status().map(|status| status.as_u16()),
            truncate_error_message(&scrub_provider_body(&e.to_string())),
        ),
        LlmError::Provider { status, body, .. } => (
            Some(*status),
            truncate_error_message(&scrub_provider_body(body)),
        ),
        // Every other variant renders through `Display`, and an `Auth`
        // message can quote a credential from a token exchange, so the same
        // scrub runs here too.
        _ => (
            None,
            truncate_error_message(&scrub_provider_body(&err.to_string())),
        ),
    }
}

/// Remove credential material from a provider error body before it is kept
/// for `/admin/status` and `/web/health`.
///
/// Providers routinely quote the rejected key or the request's auth header
/// in the error body. The snapshot is root-only, but it is also a diagnostic
/// surface operators paste into issues, and the rest of this module records
/// content-free telemetry. Reusing the store's built-in sanitizer keeps the
/// redaction rules in one place. Scrub before truncating so a secret that
/// straddles the 1 KiB boundary cannot survive as a prefix.
fn scrub_provider_body(body: &str) -> String {
    static SANITIZER: OnceLock<Sanitizer> = OnceLock::new();
    SANITIZER.get_or_init(Sanitizer::builtin).scrub(body)
}

fn truncate_error_message(message: &str) -> String {
    let mut chars = message.chars();
    let truncated: String = chars.by_ref().take(MAX_ERROR_MESSAGE_CHARS).collect();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeLlm {
        fail: bool,
    }

    #[async_trait]
    impl LlmProvider for FakeLlm {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn model(&self) -> &str {
            "fake-model"
        }

        async fn complete(&self, _request: ChatRequest) -> LlmResult<ChatResponse> {
            if self.fail {
                return Err(LlmError::Provider {
                    status: 401,
                    body: "bad token".to_string(),
                    retry_after: None,
                });
            }
            Ok(ChatResponse {
                text: "pong".to_string(),
                usage: Some(Usage {
                    input_tokens: 2,
                    output_tokens: 1,
                }),
                model: "fake-model".to_string(),
            })
        }

        async fn complete_structured_raw(
            &self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> LlmResult<serde_json::Value> {
            self.complete(ChatRequest::user_prompt("ping"))
                .await
                .map(|_| serde_json::json!({ "ok": true }))
        }
    }

    struct TransientLlm;

    #[async_trait]
    impl LlmProvider for TransientLlm {
        fn name(&self) -> &'static str {
            "transient"
        }
        fn model(&self) -> &str {
            "transient-model"
        }
        async fn complete(&self, _: ChatRequest) -> LlmResult<ChatResponse> {
            Err(LlmError::Provider {
                status: 503,
                body: "secret provider response".to_owned(),
                retry_after: None,
            })
        }
        async fn complete_structured_raw(
            &self,
            _: ChatRequest,
            _: serde_json::Value,
        ) -> LlmResult<serde_json::Value> {
            Err(LlmError::Provider {
                status: 503,
                body: "secret provider response".to_owned(),
                retry_after: None,
            })
        }
    }

    #[tokio::test]
    async fn task_routes_keep_independent_chains_and_shared_workload_metrics() {
        use crate::fallback::{Candidate, FallbackLlmProvider};

        let health = ProviderHealth::default();
        let default: Arc<dyn LlmProvider> = Arc::new(FakeLlm { fail: false });
        let chain: Arc<dyn LlmProvider> = Arc::new(FallbackLlmProvider::new(vec![
            Candidate::new("transient", "transient-model", Arc::new(TransientLlm)),
            Candidate::new("backup", "backup-model", Arc::new(FakeLlm { fail: false })),
        ]));
        let other: Arc<dyn LlmProvider> = Arc::new(FallbackLlmProvider::new(vec![Candidate::new(
            "other",
            "other-model",
            Arc::new(FakeLlm { fail: false }),
        )]));
        let routes = health.wrap_llm_providers(
            LlmProviders {
                default: Some(default),
                overrides: [(LlmWorkload::Dream, chain), (LlmWorkload::Lint, other)].into(),
            },
            None,
        );
        assert!(routes.is_configured());
        assert!(Arc::ptr_eq(
            routes.get(LlmWorkload::Profile).unwrap(),
            routes.default.as_ref().unwrap()
        ));
        assert!(!Arc::ptr_eq(
            routes.get(LlmWorkload::Dream).unwrap(),
            routes.default.as_ref().unwrap()
        ));
        for task in [LlmWorkload::Dream, LlmWorkload::Lint] {
            routes
                .get(task)
                .unwrap()
                .complete_with_operation_id(
                    ChatRequest::user_prompt("ping"),
                    LlmOperationId::for_workload(task),
                )
                .await
                .unwrap();
        }
        assert_eq!(health.snapshot().llm.status, ProviderHealthStatus::Unknown);
        routes
            .get(LlmWorkload::Profile)
            .unwrap()
            .complete_with_operation_id(
                ChatRequest::user_prompt("ping"),
                LlmOperationId::for_workload(LlmWorkload::Profile),
            )
            .await
            .unwrap();
        let snapshot = health.snapshot();
        assert_eq!(snapshot.llm.provider.as_deref(), Some("fake"));
        assert_eq!(snapshot.llm.status, ProviderHealthStatus::Ok);
        let dream = snapshot
            .llm_task_chains
            .iter()
            .find(|row| row.task == LlmWorkload::Dream)
            .unwrap();
        assert_eq!(dream.provider, "transient");
        assert_eq!(dream.model, "transient-model");
        assert_eq!(dream.status, ProviderHealthStatus::Ok);
        assert!(dream.candidates[0].circuit_open_until.is_some());
        assert!(dream.candidates[1].last_selected);
        let lint = snapshot
            .llm_task_chains
            .iter()
            .find(|row| row.task == LlmWorkload::Lint)
            .unwrap();
        assert_eq!(lint.candidates.len(), 1);
        assert_eq!(lint.candidates[0].provider, "other");
        for task in [LlmWorkload::Dream, LlmWorkload::Lint, LlmWorkload::Profile] {
            assert_eq!(
                snapshot
                    .llm_workloads
                    .iter()
                    .find(|row| row.workload == task)
                    .unwrap()
                    .calls,
                1
            );
        }
        assert!(
            !serde_json::to_string(&snapshot)
                .unwrap()
                .contains("secret provider response")
        );
    }

    #[tokio::test]
    async fn override_only_routes_report_workloads_and_preserve_disabled_default() {
        let health = ProviderHealth::default();
        let routes = health.wrap_llm_providers(
            LlmProviders {
                default: None,
                overrides: [(
                    LlmWorkload::Dream,
                    Arc::new(FakeLlm { fail: false }) as Arc<dyn LlmProvider>,
                )]
                .into(),
            },
            None,
        );
        assert!(routes.is_configured());
        assert!(routes.get(LlmWorkload::Profile).is_none());
        routes
            .get(LlmWorkload::Dream)
            .unwrap()
            .complete_with_operation_id(
                ChatRequest::user_prompt("ping"),
                LlmOperationId::for_workload(LlmWorkload::Dream),
            )
            .await
            .unwrap();
        let snapshot = health.snapshot();
        assert_eq!(snapshot.llm.status, ProviderHealthStatus::Disabled);
        assert_eq!(snapshot.llm_task_chains[0].status, ProviderHealthStatus::Ok);
        assert_eq!(
            snapshot
                .llm_workloads
                .iter()
                .find(|row| row.workload == LlmWorkload::Dream)
                .unwrap()
                .calls,
            1
        );
        let mut old = serde_json::to_value(snapshot).unwrap();
        old.as_object_mut().unwrap().remove("llm_task_chains");
        assert!(
            serde_json::from_value::<ProviderHealthSnapshot>(old)
                .unwrap()
                .llm_task_chains
                .is_empty()
        );
        assert!(!LlmProviders::default().is_configured());
    }

    struct TaskAwareEmbedder;

    #[async_trait]
    impl Embedder for TaskAwareEmbedder {
        fn provider(&self) -> &'static str {
            "google"
        }

        fn model(&self) -> &str {
            "gemini-embedding-001"
        }

        fn dim(&self) -> u32 {
            2
        }

        async fn embed(&self, _text: &str) -> LlmResult<Vec<f32>> {
            Ok(vec![0.0, 0.0])
        }

        async fn embed_document(&self, _text: &str) -> LlmResult<Vec<f32>> {
            Ok(vec![1.0, 0.0])
        }

        async fn embed_query(&self, _text: &str) -> LlmResult<Vec<f32>> {
            Ok(vec![0.0, 1.0])
        }
    }

    /// Records the operation id each operation-aware call receives.
    #[derive(Default)]
    struct OperationIdLlm {
        seen: Mutex<Vec<LlmOperationId>>,
    }

    #[async_trait]
    impl LlmProvider for OperationIdLlm {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn model(&self) -> &str {
            "fake-model"
        }

        async fn complete(&self, _request: ChatRequest) -> LlmResult<ChatResponse> {
            Ok(ChatResponse {
                text: "pong".to_string(),
                usage: Some(Usage {
                    input_tokens: 2,
                    output_tokens: 1,
                }),
                model: "fake-model".to_string(),
            })
        }

        async fn complete_with_operation_id(
            &self,
            request: ChatRequest,
            operation_id: LlmOperationId,
        ) -> LlmResult<ChatResponse> {
            self.seen.lock().unwrap().push(operation_id);
            self.complete(request).await
        }

        async fn complete_structured_raw(
            &self,
            _request: ChatRequest,
            _schema: serde_json::Value,
        ) -> LlmResult<serde_json::Value> {
            Ok(serde_json::json!({ "ok": true }))
        }

        async fn complete_structured_raw_with_operation_id(
            &self,
            request: ChatRequest,
            schema: serde_json::Value,
            operation_id: LlmOperationId,
        ) -> LlmResult<serde_json::Value> {
            self.seen.lock().unwrap().push(operation_id);
            self.complete_structured_raw(request, schema).await
        }
    }

    #[tokio::test]
    async fn llm_wrapper_forwards_the_callers_operation_id() {
        let health = ProviderHealth::default();
        let inner = Arc::new(OperationIdLlm::default());
        let llm = health.wrap_llm_provider(inner.clone(), "openai", "gpt-test", None);
        let id = LlmOperationId::for_workload(LlmWorkload::Consolidation);

        llm.complete_with_operation_id(ChatRequest::user_prompt("ping"), id.clone())
            .await
            .unwrap();
        llm.complete_structured_raw_with_operation_id(
            ChatRequest::user_prompt("ping"),
            serde_json::json!({}),
            id.clone(),
        )
        .await
        .unwrap();

        assert_eq!(*inner.seen.lock().unwrap(), vec![id.clone(), id.clone()]);
        let snapshot = health.snapshot();
        assert_eq!(snapshot.llm.status, ProviderHealthStatus::Ok);
        let consolidation = snapshot
            .llm_workloads
            .iter()
            .find(|row| row.workload == LlmWorkload::Consolidation)
            .unwrap();
        assert_eq!(
            (
                consolidation.calls,
                consolidation.successes,
                consolidation.errors,
                consolidation.usage_reported_calls,
                consolidation.reported_input_tokens,
                consolidation.reported_output_tokens,
            ),
            (2, 2, 0, 1, 2, 1)
        );
        assert!(consolidation.estimated_input_tokens > 0);
        assert!(consolidation.estimated_output_tokens > 0);
        assert!(consolidation.latency_p50_upper_us.is_some());
        assert!(
            !id.to_string().contains(LlmWorkload::Consolidation.as_str()),
            "the workload label must not change the provider wire id"
        );
    }

    #[tokio::test]
    async fn llm_wrapper_records_unknown_success_and_error() {
        let health = ProviderHealth::default();
        let retry_hint =
            "ai-memory llm-test --provider anthropic-oauth --model claude-sonnet-4-6 --prompt ping"
                .to_string();
        let llm = health.wrap_llm_provider(
            Arc::new(FakeLlm { fail: false }),
            "anthropic-oauth",
            "claude-sonnet-4-6",
            Some(retry_hint.clone()),
        );

        let before = health.snapshot().llm;
        assert_eq!(before.status, ProviderHealthStatus::Unknown);
        assert_eq!(before.provider.as_deref(), Some("anthropic-oauth"));
        assert_eq!(before.model.as_deref(), Some("claude-sonnet-4-6"));
        assert!(before.retry_hint.is_none());

        llm.complete(ChatRequest::user_prompt("ping"))
            .await
            .unwrap();
        let snapshot = health.snapshot();
        let after_success = snapshot.llm;
        assert_eq!(after_success.status, ProviderHealthStatus::Ok);
        assert!(after_success.last_call_at.is_some());
        assert!(after_success.last_success_at.is_some());
        assert!(after_success.last_error_message.is_none());
        let unspecified = snapshot
            .llm_workloads
            .iter()
            .find(|row| row.workload == LlmWorkload::Unspecified)
            .unwrap();
        assert_eq!(unspecified.calls, 1);
        assert_eq!(unspecified.usage_reported_calls, 1);
        assert_eq!(unspecified.reported_input_tokens, 2);
        assert_eq!(unspecified.reported_output_tokens, 1);

        let llm = health.wrap_llm_provider(
            Arc::new(FakeLlm { fail: true }),
            "anthropic-oauth",
            "claude-sonnet-4-6",
            Some(retry_hint.clone()),
        );
        let err = llm.complete(ChatRequest::user_prompt("ping")).await;
        assert!(err.is_err());
        let after_error = health.snapshot().llm;
        assert_eq!(after_error.status, ProviderHealthStatus::Error);
        assert_eq!(after_error.last_error_status, Some(401));
        assert_eq!(after_error.last_error_message.as_deref(), Some("bad token"));
        assert_eq!(after_error.retry_hint.as_deref(), Some(retry_hint.as_str()));
    }

    /// Provider errors often quote the rejected credential. The health
    /// snapshot keeps the actionable text but never the secret it carried.
    #[test]
    fn provider_error_bodies_are_scrubbed_before_they_reach_the_snapshot() {
        let body = r#"{"error":{"message":"Invalid API key sk-ant-api03-abcdefghijklmnopqrstuvwxyz012345","authorization":"Bearer abcdef0123456789ABCDEF0123456789"}}"#;
        let (status, message) = error_status_and_message(&LlmError::Provider {
            status: 401,
            body: body.to_string(),
            retry_after: None,
        });
        assert_eq!(status, Some(401));
        assert!(!message.contains("sk-ant-api03"), "{message}");
        assert!(!message.contains("abcdef0123456789"), "{message}");
        assert!(
            message.contains("Invalid API key"),
            "the actionable text must survive redaction: {message}"
        );
    }

    /// The other arms of `error_status_and_message` render through `Display`,
    /// and an `Auth` message can quote a credential: it is scrubbed like a
    /// provider body, and ordinary text survives. reqwest already leaves a
    /// URL's user information out of a transport error; the `Http` case pins
    /// that the password stays out of the snapshot.
    #[tokio::test]
    async fn http_and_auth_error_messages_are_scrubbed_before_they_reach_the_snapshot() {
        let (_, auth) = error_status_and_message(&LlmError::Auth(
            "token exchange failed for client_secret=hunter2-secret at https://id.example/token"
                .into(),
        ));
        assert!(!auth.contains("hunter2-secret"), "{auth}");
        assert!(auth.contains("token exchange failed"), "{auth}");

        let url = "http://alice:hunter2-pass@127.0.0.1:9/v1/chat";
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let http_err = client
            .get(url)
            .send()
            .await
            .expect_err("a closed port must fail to connect");
        let llm_err = LlmError::Http(http_err);
        let (status, message) = error_status_and_message(&llm_err);
        assert_eq!(status, None);
        assert!(!message.contains("hunter2-pass"), "{message}");
    }

    /// #1981: the counters say when they started, the value holds while they
    /// count, and a reset restarts both, so two snapshots with the same
    /// `llm_workloads_started_ms` measure one window.
    #[tokio::test]
    async fn workload_counters_report_when_they_started() {
        let health = ProviderHealth::default();
        let disabled = health.snapshot();
        assert!(disabled.llm_workloads.is_empty());
        assert_eq!(disabled.llm_workloads_started_ms, None);

        let before = u64::try_from(Timestamp::now().as_millisecond()).unwrap();
        let llm = health.wrap_llm_provider(Arc::new(FakeLlm { fail: false }), "openai", "m", None);
        let started = health.snapshot().llm_workloads_started_ms.unwrap();
        assert!(started >= before, "{started} < {before}");
        llm.complete(ChatRequest::user_prompt("ping"))
            .await
            .unwrap();
        let counted = health.snapshot();
        assert_eq!(counted.llm_workloads_started_ms, Some(started));
        assert_eq!(
            counted
                .llm_workloads
                .iter()
                .map(|row| row.calls)
                .sum::<u64>(),
            1
        );

        std::thread::sleep(Duration::from_millis(2));
        let _llm = health.wrap_llm_provider(Arc::new(FakeLlm { fail: false }), "openai", "m", None);
        let reset = health.snapshot();
        assert!(reset.llm_workloads_started_ms.unwrap() > started);
        assert!(reset.llm_workloads.iter().all(|row| row.calls == 0));

        let json = serde_json::to_value(&reset).unwrap();
        assert_eq!(
            json["llm_workloads_started_ms"],
            reset.llm_workloads_started_ms.unwrap()
        );
    }

    #[test]
    fn a_snapshot_from_an_older_server_has_no_workload_start() {
        let mut json = serde_json::to_value(ProviderHealthSnapshot::default()).unwrap();
        json.as_object_mut()
            .unwrap()
            .remove("llm_workloads_started_ms")
            .unwrap();
        let parsed: ProviderHealthSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.llm_workloads_started_ms, None);
    }

    #[test]
    fn workload_snapshot_is_bounded_redacted_and_percentiled() {
        let workloads = LlmWorkloadHealth::default();
        let request = ChatRequest::user_prompt("do not expose this private prompt");
        let response = Ok(ChatResponse {
            text: "private provider output".into(),
            usage: Some(Usage {
                input_tokens: 11,
                output_tokens: 3,
            }),
            model: "fake".into(),
        });
        workloads.record(
            LlmWorkload::Rerank,
            Duration::from_millis(40),
            estimate_request_tokens(&request),
            &response,
            |output| estimate_text_tokens(&output.text),
            |output| output.usage,
        );
        let failure: LlmResult<ChatResponse> = Err(LlmError::Provider {
            status: 429,
            body: "secret upstream body".into(),
            retry_after: None,
        });
        workloads.record(
            LlmWorkload::Rerank,
            Duration::from_secs(12),
            estimate_request_tokens(&request),
            &failure,
            |output| estimate_text_tokens(&output.text),
            |output| output.usage,
        );
        workloads.record(
            LlmWorkload::Rerank,
            Duration::from_millis(20),
            estimate_request_tokens(&request),
            &response,
            |output| estimate_text_tokens(&output.text),
            |output| output.usage,
        );

        let row = workloads
            .snapshot()
            .0
            .into_iter()
            .find(|row| row.workload == LlmWorkload::Rerank)
            .unwrap();
        assert_eq!((row.calls, row.successes, row.errors), (3, 2, 1));
        assert_eq!(
            (row.reported_input_tokens, row.reported_output_tokens),
            (22, 6)
        );
        assert_eq!(row.usage_reported_calls, 2);
        assert_eq!(row.status, ProviderHealthStatus::Ok);
        assert!(row.last_success_at.is_some());
        assert_eq!(row.latency_p50_upper_us, Some(50_000));
        assert_eq!(row.latency_p95_upper_us, None, "p95 is above 10 seconds");
        assert!(
            row.last_error_at.is_some(),
            "a later success must not erase the last error evidence"
        );
        assert_eq!(row.last_error_class.as_deref(), Some("provider"));
        assert_eq!(row.last_error_status, Some(429));
        let json = serde_json::to_string(&row).unwrap();
        for secret in ["private prompt", "provider output", "upstream body"] {
            assert!(!json.contains(secret), "telemetry leaked {secret}: {json}");
        }
    }

    #[test]
    fn structured_input_estimate_includes_the_schema() {
        let request = ChatRequest::user_prompt("x");
        let schema = serde_json::json!({
            "type": "object",
            "description": "s".repeat(400),
        });
        assert!(
            estimate_structured_input_tokens(&request, &schema)
                > estimate_request_tokens(&request) + 90
        );
    }

    #[tokio::test]
    async fn embedder_wrapper_records_and_preserves_task_specific_methods() {
        let health = ProviderHealth::default();
        let embedder = health.wrap_embedder(
            Arc::new(TaskAwareEmbedder),
            "google",
            "gemini-embedding-001",
            2,
        );

        let before = health.snapshot().embedding;
        assert_eq!(before.status, ProviderHealthStatus::Unknown);
        assert_eq!(before.dim, Some(2));

        assert_eq!(
            embedder.embed_document("doc").await.unwrap(),
            vec![1.0, 0.0]
        );
        assert_eq!(embedder.embed_query("query").await.unwrap(), vec![0.0, 1.0]);

        let after = health.snapshot().embedding;
        assert_eq!(after.status, ProviderHealthStatus::Ok);
        assert!(after.last_call_at.is_some());
    }

    /// Every configured embedder is wrapped in `HealthRecordingEmbedder`
    /// before reaching the rest of the server (`serve.rs`'s
    /// `wrap_embedder`), so a caller of `model_identity` — the
    /// refuse-on-mismatch check, backfill, retrieval, cleanup — only ever
    /// sees the wrapper, never the inner embedder directly. Without the
    /// wrapper's own `model_identity` override, the default trait impl
    /// (`self.model().to_string()`) would silently discard a document
    /// prefix's identity fingerprint. `TaskAwareEmbedder` doesn't
    /// distinguish this (it never overrides `model_identity` either, so a
    /// missing wrapper override would coincidentally still pass against
    /// it); a real `OpenAiCompatEmbedder` with a document prefix set does.
    #[test]
    fn embedder_wrapper_forwards_the_inner_model_identity_override() {
        let inner =
            crate::OpenAiCompatEmbedder::new("http://localhost:9/v1", None, "nomic-embed-text", 8)
                .expect("embedder builds")
                .with_prefixes("query: ", "passage: ");
        let inner_identity = inner.model_identity();
        assert_ne!(
            inner_identity,
            inner.model(),
            "the fixture must actually have a distinct identity, or this test proves nothing"
        );

        let health = ProviderHealth::default();
        let wrapped = health.wrap_embedder(Arc::new(inner), "openai-compat", "nomic-embed-text", 8);
        assert_eq!(wrapped.model_identity(), inner_identity);
    }

    #[test]
    fn provider_health_status_wire_labels() {
        for (status, label) in [
            (ProviderHealthStatus::Disabled, "disabled"),
            (ProviderHealthStatus::Unknown, "unknown"),
            (ProviderHealthStatus::Ok, "ok"),
            (ProviderHealthStatus::Error, "error"),
        ] {
            assert_eq!(status.as_str(), label);
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::json!(label)
            );
            assert_eq!(
                serde_json::from_value::<ProviderHealthStatus>(serde_json::json!(label)).unwrap(),
                status
            );
        }
    }

    struct ScriptedOutcomes {
        seq: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for ScriptedOutcomes {
        fn name(&self) -> &'static str {
            "scripted"
        }

        fn model(&self) -> &str {
            "scripted-model"
        }

        async fn complete(&self, _request: ChatRequest) -> LlmResult<ChatResponse> {
            let i = self.seq.fetch_add(1, Ordering::SeqCst);
            match i % 4 {
                0 => Ok(ChatResponse {
                    text: "private-completion-body-999".into(),
                    usage: None,
                    model: "scripted-model".into(),
                }),
                1 => Err(LlmError::Provider {
                    status: 429,
                    body: "rate limited sk-secret-12345".into(),
                    retry_after: None,
                }),
                2 => Err(LlmError::Provider {
                    status: 402,
                    body:
                        r#"{"error":{"message":"Insufficient credits sk-secret-12345","code":402}}"#
                            .into(),
                    retry_after: None,
                }),
                _ => Err(LlmError::Provider {
                    status: 500,
                    body: "upstream panic with key sk-secret-12345".into(),
                    retry_after: None,
                }),
            }
        }

        async fn complete_structured_raw(
            &self,
            request: ChatRequest,
            _schema: serde_json::Value,
        ) -> LlmResult<serde_json::Value> {
            self.complete(request)
                .await
                .map(|_| serde_json::json!({"canary_body": "private-completion-body-999"}))
        }
    }

    #[tokio::test]
    async fn recent_runs_ring_is_bounded_newest_first_and_content_free() {
        use crate::scheduler::{LlmSchedulerConfig, LlmSlotScheduler};

        let health = ProviderHealth::default();
        let scheduler = LlmSlotScheduler::new(LlmSchedulerConfig {
            max_concurrent: 4,
            max_background_per_project: 2,
        });
        let routes = health.wrap_llm_providers_scheduled(
            LlmProviders {
                default: Some(Arc::new(ScriptedOutcomes {
                    seq: std::sync::atomic::AtomicUsize::new(0),
                })),
                overrides: HashMap::new(),
            },
            None,
            scheduler,
        );
        let llm = routes.default.as_ref().unwrap();

        // Record 64 provider calls (indices 0..=63) plus 1 direct rerank call = 65 total!
        for idx in 0..64 {
            let workload = if idx % 2 == 0 {
                LlmWorkload::Consolidation
            } else {
                LlmWorkload::QueryAnswer
            };
            let op_id = LlmOperationId::for_workload(workload).with_subject(LlmSubject {
                workspace: Some("ws".into()),
                project: Some(format!("proj-{idx}")),
                user: Some("alice-secret-user".into()),
            });
            let _ = llm
                .complete_with_operation_id(
                    ChatRequest::user_prompt("confidential-prompt-text-777"),
                    op_id,
                )
                .await;
        }
        let rerank_err: LlmResult<Vec<()>> = Err(LlmError::Provider {
            status: 500,
            body: "rerank failure sk-secret-12345".into(),
            retry_after: None,
        });
        health.record_rerank_result(Duration::from_millis(7), 12, &rerank_err, None);

        let snapshot = health.snapshot();
        assert_eq!(snapshot.recent_runs.len(), MAX_RECENT_LLM_RUNS);
        assert!(snapshot.llm_scheduler.is_some());

        // Newest-first: entry 0 is the 65th call (direct rerank 500 -> Failed),
        // entry 1 is idx=63 (63 % 4 == 3 -> 500 Failed),
        // entry 2 is idx=62 (62 % 4 == 2 -> 402 QuotaExhausted),
        // entry 3 is idx=61 (61 % 4 == 1 -> 429 RateLimited),
        // entry 4 is idx=60 (60 % 4 == 0 -> Ok Succeeded).
        assert_eq!(snapshot.recent_runs[0].workload, "rerank");
        assert_eq!(snapshot.recent_runs[0].priority, "foreground");
        assert_eq!(snapshot.recent_runs[0].outcome, LlmRunOutcome::Failed);
        assert_eq!(snapshot.recent_runs[0].status, Some(500));
        assert_eq!(snapshot.recent_runs[0].duration_ms, 7);

        assert_eq!(snapshot.recent_runs[1].project.as_deref(), Some("proj-63"));
        assert_eq!(snapshot.recent_runs[1].outcome, LlmRunOutcome::Failed);
        assert_eq!(snapshot.recent_runs[1].status, Some(500));
        assert_eq!(snapshot.recent_runs[1].priority, "foreground");

        assert_eq!(snapshot.recent_runs[2].project.as_deref(), Some("proj-62"));
        assert_eq!(
            snapshot.recent_runs[2].outcome,
            LlmRunOutcome::QuotaExhausted
        );
        assert_eq!(snapshot.recent_runs[2].status, Some(402));
        assert_eq!(snapshot.recent_runs[2].priority, "background");

        assert_eq!(snapshot.recent_runs[3].project.as_deref(), Some("proj-61"));
        assert_eq!(snapshot.recent_runs[3].outcome, LlmRunOutcome::RateLimited);
        assert_eq!(snapshot.recent_runs[3].status, Some(429));

        assert_eq!(snapshot.recent_runs[4].project.as_deref(), Some("proj-60"));
        assert_eq!(snapshot.recent_runs[4].outcome, LlmRunOutcome::Succeeded);
        assert_eq!(snapshot.recent_runs[4].status, None);

        // Oldest retained entry is idx=15 (64 calls idx 15..=63 = 49 + 1 rerank = 50).
        assert_eq!(snapshot.recent_runs[49].project.as_deref(), Some("proj-15"));

        let runs_json = serde_json::to_string(&snapshot.recent_runs).unwrap();
        for forbidden in [
            "sk-secret-12345",
            "confidential-prompt-text-777",
            "private-completion-body-999",
            "alice-secret-user",
            "upstream panic",
            "Insufficient credits",
        ] {
            assert!(
                !runs_json.contains(forbidden),
                "recent_runs leaked {forbidden}: {runs_json}"
            );
        }

        // Backwards compatibility: an older server payload omitting `llm_scheduler`
        // and `recent_runs` still deserializes cleanly.
        let mut legacy = serde_json::to_value(&snapshot).unwrap();
        legacy.as_object_mut().unwrap().remove("llm_scheduler");
        legacy.as_object_mut().unwrap().remove("recent_runs");
        let parsed: ProviderHealthSnapshot = serde_json::from_value(legacy).unwrap();
        assert!(parsed.llm_scheduler.is_none());
        assert!(parsed.recent_runs.is_empty());
    }
}
